//! 统一插件设置窗口（独立 `--settings` 子进程），分 Tab 管理所有插件配置并写回 config-plugins.toml。

use std::sync::Mutex;

use cpui::{App, Appearance, Color, Locale, Options, Theme, Ui};

#[cfg(all(windows, feature = "plugin-input"))]
use crate::plugins::input::config::{DefaultMode, InputConfig, ThemeMode};
#[cfg(all(windows, feature = "plugin-mail"))]
use crate::plugins::mail::config::{MailAccount, MailConfig};
#[cfg(all(windows, feature = "plugin-shot"))]
use crate::plugins::shot::config::{SaveFormat, ShotConfig};
#[cfg(all(windows, feature = "plugin-weather"))]
use crate::plugins::weather::config::{Place, WeatherConfig};

const SETTINGS_TITLE: &str = "QuickFile 插件设置";

fn settings_pids() -> &'static Mutex<Vec<u32>> {
    static PIDS: std::sync::OnceLock<Mutex<Vec<u32>>> = std::sync::OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn open_settings_window() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow,
        };
        let title: Vec<u16> = SETTINGS_TITLE
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let existing = FindWindowW(std::ptr::null(), title.as_ptr());
            if !existing.is_null() {
                ShowWindow(existing, SW_RESTORE);
                SetForegroundWindow(existing);
                return;
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Ok(child) = std::process::Command::new(exe).arg("--settings").spawn() {
            if let Ok(mut list) = settings_pids().lock() {
                list.push(child.id());
            }
        }
    }
}

pub fn close_settings_window() {
    #[cfg(windows)]
    {
        let pids: Vec<u32> = settings_pids()
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        for pid in pids {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .spawn();
        }
    }
}

pub fn run_settings_process() {
    let dark = system_dark();
    let theme = if dark {
        Theme {
            accent: Color::hex(0x0A84FF),
            radius_sm: 6.0,
            radius: 9.0,
            radius_lg: 12.0,
            ..Theme::dark()
        }
    } else {
        Theme {
            accent: Color::hex(0x007AFF),
            radius_sm: 6.0,
            radius: 9.0,
            radius_lg: 12.0,
            ..Theme::light()
        }
    };
    let (win_w, win_h) = (560u32, 620u32);
    let mut options = Options::new(SETTINGS_TITLE)
        .size(win_w, win_h)
        .min_size(520, 440)
        .resizable(true)
        .appearance(if dark { Appearance::Dark } else { Appearance::Light })
        .locale(Locale::zh_cn())
        .theme(theme);
    if let Some((x, y)) = centered_work_area_pos(win_w as f32, win_h as f32) {
        options = options.position(x, y);
    }
    let _ = cpui::run(options, PluginSettingsApp::new(dark));
}

#[cfg(windows)]
fn centered_work_area_pos(log_w: f32, log_h: f32) -> Option<(f32, f32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = (dpi_x as f32 / 96.0).max(1.0);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..std::mem::zeroed()
        };
        if GetMonitorInfoW(mon, &mut mi) != 0 {
            let rc = mi.rcWork;
            let phys_w = log_w * scale;
            let phys_h = log_h * scale;
            let x = (rc.left as f32 + ((rc.right - rc.left) as f32 - phys_w) / 2.0) / scale;
            let y = (rc.top as f32 + ((rc.bottom - rc.top) as f32 - phys_h) / 2.0) / scale;
            return Some((x, y));
        }
    }
    None
}

#[cfg(not(windows))]
fn centered_work_area_pos(_log_w: f32, _log_h: f32) -> Option<(f32, f32)> {
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    #[cfg(all(windows, feature = "plugin-input"))]
    Input,
    #[cfg(all(windows, feature = "plugin-weather"))]
    Weather,
    #[cfg(all(windows, feature = "plugin-mail"))]
    Mail,
    #[cfg(all(windows, feature = "plugin-shot"))]
    Shot,
    Empty,
}

impl Tab {
    fn all() -> Vec<Tab> {
        let mut v = Vec::new();
        #[cfg(all(windows, feature = "plugin-input"))]
        v.push(Tab::Input);
        #[cfg(all(windows, feature = "plugin-weather"))]
        v.push(Tab::Weather);
        #[cfg(all(windows, feature = "plugin-mail"))]
        v.push(Tab::Mail);
        #[cfg(all(windows, feature = "plugin-shot"))]
        v.push(Tab::Shot);
        if v.is_empty() {
            v.push(Tab::Empty);
        }
        v
    }

    fn label(self) -> &'static str {
        match self {
            #[cfg(all(windows, feature = "plugin-input"))]
            Tab::Input => "万能输入",
            #[cfg(all(windows, feature = "plugin-weather"))]
            Tab::Weather => "天气",
            #[cfg(all(windows, feature = "plugin-mail"))]
            Tab::Mail => "邮箱验证码",
            #[cfg(all(windows, feature = "plugin-shot"))]
            Tab::Shot => "截图录屏",
            Tab::Empty => "暂无插件",
        }
    }
}

#[derive(Clone, Copy)]
struct Pal {
    canvas_bg: Color,
    card_bg: Color,
    card_border: Color,
    divider: Color,
    text_primary: Color,
    text_muted: Color,
    accent: Color,
}

fn pal_for(dark: bool) -> Pal {
    if dark {
        Pal {
            canvas_bg: Color::hex(0x18181C),
            card_bg: Color::hex(0x222228),
            card_border: Color::hex(0xFFFFFF).alpha(0.08),
            divider: Color::hex(0xFFFFFF).alpha(0.07),
            text_primary: Color::hex(0xF5F5F7),
            text_muted: Color::hex(0x9A9AA4),
            accent: Color::hex(0x0A84FF),
        }
    } else {
        Pal {
            canvas_bg: Color::hex(0xF4F5F8),
            card_bg: Color::hex(0xFFFFFF),
            card_border: Color::hex(0x000000).alpha(0.08),
            divider: Color::hex(0x000000).alpha(0.06),
            text_primary: Color::hex(0x1D1D1F),
            text_muted: Color::hex(0x6E6E77),
            accent: Color::hex(0x007AFF),
        }
    }
}

struct PluginSettingsApp {
    dark: bool,
    tab: Tab,
    status: String,
    // 万能输入
    #[cfg(all(windows, feature = "plugin-input"))]
    input_cfg: InputConfig,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_width_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_opacity_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_max_results_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_max_entries_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_rebuild_hours_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_exclude_dirs_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_tr_max_txt: String,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_all_drives: Vec<String>,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_shortcuts: Vec<(&'static str, &'static str, String)>,
    // 天气
    #[cfg(all(windows, feature = "plugin-weather"))]
    weather_cfg: WeatherConfig,
    #[cfg(all(windows, feature = "plugin-weather"))]
    weather_cache_min_txt: String,
    #[cfg(all(windows, feature = "plugin-weather"))]
    weather_margin_txt: String,
    #[cfg(all(windows, feature = "plugin-weather"))]
    weather_width_txt: String,
    #[cfg(all(windows, feature = "plugin-weather"))]
    weather_timeout_txt: String,
    #[cfg(all(windows, feature = "plugin-weather"))]
    weather_places_txt: Vec<(String, String, String)>,
    // 邮箱验证码
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_cfg: MailConfig,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_poll_txt: String,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_wait_int_txt: String,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_wait_to_txt: String,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_margin_txt: String,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_width_txt: String,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_patterns_txt: String,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_acc_ports: Vec<String>,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_acc_senders: Vec<String>,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_acc_subjects: Vec<String>,
    #[cfg(all(windows, feature = "plugin-mail"))]
    mail_acc_patterns: Vec<String>,
    // 截图录屏
    #[cfg(all(windows, feature = "plugin-shot"))]
    shot_cfg: ShotConfig,
    #[cfg(all(windows, feature = "plugin-shot"))]
    shot_scroll_step_txt: String,
    #[cfg(all(windows, feature = "plugin-shot"))]
    shot_max_h_txt: String,
    #[cfg(all(windows, feature = "plugin-shot"))]
    shot_low_match_txt: String,
}

impl PluginSettingsApp {
    fn new(dark: bool) -> Self {
        let tabs = Tab::all();
        #[cfg(all(windows, feature = "plugin-input"))]
        let input_cfg = InputConfig::load();
        #[cfg(all(windows, feature = "plugin-input"))]
        let input_shortcuts = [
            ("auto", "自动"),
            ("file", "文件"),
            ("translate", "翻译"),
            ("web", "网页"),
            ("calc", "计算"),
            ("base64", "B64"),
            ("qr", "二维码"),
            ("ping", "Ping"),
            ("ssh", "SSH"),
            ("rdp", "RDP"),
            ("tcp", "TCP"),
            ("color", "颜色"),
            ("url", "URL"),
        ]
        .into_iter()
        .map(|(k, lbl)| (k, lbl, input_cfg.mode_shortcuts.get(k).cloned().unwrap_or_default()))
        .collect();

        #[cfg(all(windows, feature = "plugin-weather"))]
        let weather_cfg = WeatherConfig::load();
        #[cfg(all(windows, feature = "plugin-weather"))]
        let weather_places_txt = weather_cfg
            .places
            .iter()
            .map(|p| (p.name.clone(), p.lat.to_string(), p.lon.to_string()))
            .collect();

        #[cfg(all(windows, feature = "plugin-mail"))]
        let mail_cfg = MailConfig::load();
        #[cfg(all(windows, feature = "plugin-mail"))]
        let mail_acc_ports = mail_cfg.accounts.iter().map(|a| a.imap_port.to_string()).collect();
        #[cfg(all(windows, feature = "plugin-mail"))]
        let mail_acc_senders = mail_cfg.accounts.iter().map(|a| a.sender_filter.join(", ")).collect();
        #[cfg(all(windows, feature = "plugin-mail"))]
        let mail_acc_subjects = mail_cfg.accounts.iter().map(|a| a.subject_filter.join(", ")).collect();
        #[cfg(all(windows, feature = "plugin-mail"))]
        let mail_acc_patterns = mail_cfg.accounts.iter().map(|a| a.custom_patterns.join("\n")).collect();

        #[cfg(all(windows, feature = "plugin-shot"))]
        let shot_cfg = ShotConfig::load();

        Self {
            dark,
            tab: tabs[0],
            status: String::new(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_width_txt: (input_cfg.width.round() as i32).to_string(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_opacity_txt: format!("{:.2}", input_cfg.opacity),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_max_results_txt: input_cfg.max_file_results.to_string(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_max_entries_txt: input_cfg.max_index_entries.to_string(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_rebuild_hours_txt: input_cfg.index_rebuild_interval_hours.to_string(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_exclude_dirs_txt: input_cfg.exclude_dirs.join("\n"),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_tr_max_txt: input_cfg.translate.translate_max_chars.to_string(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_all_drives: available_drives(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_shortcuts,
            #[cfg(all(windows, feature = "plugin-input"))]
            input_cfg,
            #[cfg(all(windows, feature = "plugin-weather"))]
            weather_cache_min_txt: weather_cfg.cache_minutes.to_string(),
            #[cfg(all(windows, feature = "plugin-weather"))]
            weather_margin_txt: weather_cfg.margin.to_string(),
            #[cfg(all(windows, feature = "plugin-weather"))]
            weather_width_txt: weather_cfg.card_width.to_string(),
            #[cfg(all(windows, feature = "plugin-weather"))]
            weather_timeout_txt: weather_cfg.api_timeout_secs.to_string(),
            #[cfg(all(windows, feature = "plugin-weather"))]
            weather_places_txt,
            #[cfg(all(windows, feature = "plugin-weather"))]
            weather_cfg,
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_poll_txt: mail_cfg.poll_interval_secs.to_string(),
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_wait_int_txt: mail_cfg.wait_interval_secs.to_string(),
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_wait_to_txt: mail_cfg.wait_timeout_secs.to_string(),
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_margin_txt: mail_cfg.margin.to_string(),
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_width_txt: mail_cfg.card_width.to_string(),
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_patterns_txt: mail_cfg.custom_patterns.join("\n"),
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_acc_ports,
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_acc_senders,
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_acc_subjects,
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_acc_patterns,
            #[cfg(all(windows, feature = "plugin-mail"))]
            mail_cfg,
            #[cfg(all(windows, feature = "plugin-shot"))]
            shot_scroll_step_txt: shot_cfg.auto_scroll_step.to_string(),
            #[cfg(all(windows, feature = "plugin-shot"))]
            shot_max_h_txt: shot_cfg.max_height.to_string(),
            #[cfg(all(windows, feature = "plugin-shot"))]
            shot_low_match_txt: shot_cfg.manual_low_match_limit.to_string(),
            #[cfg(all(windows, feature = "plugin-shot"))]
            shot_cfg,
        }
    }

    fn save_all(&mut self) {
        let mut errs: Vec<String> = Vec::new();
        let mut need_restart = false;

        #[cfg(all(windows, feature = "plugin-input"))]
        {
            if let Ok(n) = self.input_width_txt.trim().parse::<f32>() {
                self.input_cfg.width = n.clamp(420.0, 1200.0);
            }
            if let Ok(n) = self.input_opacity_txt.trim().parse::<f32>() {
                self.input_cfg.opacity = n.clamp(0.4, 1.0);
            }
            if let Ok(n) = self.input_max_results_txt.trim().parse::<usize>() {
                self.input_cfg.max_file_results = n.clamp(10, 1000);
            }
            if let Ok(n) = self.input_max_entries_txt.trim().parse::<usize>() {
                self.input_cfg.max_index_entries = n;
            }
            if let Ok(n) = self.input_rebuild_hours_txt.trim().parse::<u32>() {
                self.input_cfg.index_rebuild_interval_hours = n;
            }
            if let Ok(n) = self.input_tr_max_txt.trim().parse::<usize>() {
                self.input_cfg.translate.translate_max_chars = n.clamp(20, 10000);
            }
            self.input_cfg.exclude_dirs = self
                .input_exclude_dirs_txt
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            self.input_cfg.mode_shortcuts.clear();
            for (k, _, v) in &self.input_shortcuts {
                if let Some(ch) = v.trim().chars().next() {
                    self.input_cfg.mode_shortcuts.insert((*k).to_string(), ch.to_string());
                }
            }
            if let Err(e) = self.input_cfg.save_section() {
                errs.push(e);
            } else {
                crate::plugins::input::notify_ipc(crate::plugins::input::WM_INPUT_CONFIG_RELOAD);
            }
        }

        #[cfg(all(windows, feature = "plugin-weather"))]
        {
            if let Ok(n) = self.weather_cache_min_txt.trim().parse::<f64>() {
                self.weather_cfg.cache_minutes = n.clamp(1.0, 10080.0);
            }
            if let Ok(n) = self.weather_margin_txt.trim().parse::<f32>() {
                self.weather_cfg.margin = n.clamp(0.0, 500.0);
            }
            if let Ok(n) = self.weather_width_txt.trim().parse::<f32>() {
                self.weather_cfg.card_width = n.clamp(200.0, 800.0);
            }
            if let Ok(n) = self.weather_timeout_txt.trim().parse::<f64>() {
                self.weather_cfg.api_timeout_secs = n.clamp(1.0, 3600.0);
            }
            let places: Vec<Place> = self
                .weather_places_txt
                .iter()
                .filter_map(|(n, la, lo)| {
                    let name = n.trim();
                    let lat = la.trim().parse::<f64>().ok()?;
                    let lon = lo.trim().parse::<f64>().ok()?;
                    if name.is_empty() { None } else { Some(Place { name: name.into(), lat, lon }) }
                })
                .collect();
            if !places.is_empty() {
                self.weather_cfg.places = places;
            }
            if let Err(e) = crate::plugins_config::replace_section(
                "weather",
                &self.weather_cfg.to_toml_section(),
            ) {
                errs.push(e);
            } else {
                need_restart = true;
            }
        }

        #[cfg(all(windows, feature = "plugin-mail"))]
        {
            if let Ok(n) = self.mail_poll_txt.trim().parse::<u64>() {
                self.mail_cfg.poll_interval_secs = n;
            }
            if let Ok(n) = self.mail_wait_int_txt.trim().parse::<u64>() {
                self.mail_cfg.wait_interval_secs = n.max(2);
            }
            if let Ok(n) = self.mail_wait_to_txt.trim().parse::<u64>() {
                self.mail_cfg.wait_timeout_secs = n.max(10);
            }
            if let Ok(n) = self.mail_margin_txt.trim().parse::<f32>() {
                self.mail_cfg.margin = n.clamp(0.0, 200.0);
            }
            if let Ok(n) = self.mail_width_txt.trim().parse::<f32>() {
                self.mail_cfg.card_width = n.clamp(220.0, 520.0);
            }
            self.mail_cfg.custom_patterns = split_lines(&self.mail_patterns_txt);
            for (i, acc) in self.mail_cfg.accounts.iter_mut().enumerate() {
                if let Some(s) = self.mail_acc_ports.get(i) {
                    if let Ok(p) = s.trim().parse::<u16>() {
                        acc.imap_port = p;
                    }
                }
                if let Some(s) = self.mail_acc_senders.get(i) {
                    acc.sender_filter = split_csv(s);
                }
                if let Some(s) = self.mail_acc_subjects.get(i) {
                    acc.subject_filter = split_csv(s);
                }
                if let Some(s) = self.mail_acc_patterns.get(i) {
                    acc.custom_patterns = split_lines(s);
                }
            }
            if let Err(e) = crate::plugins_config::replace_section_with_arrays(
                "mail",
                Some("mail.accounts"),
                &self.mail_cfg.to_toml_section(),
            ) {
                errs.push(e);
            } else {
                need_restart = true;
            }
        }

        #[cfg(all(windows, feature = "plugin-shot"))]
        {
            if let Ok(n) = self.shot_scroll_step_txt.trim().parse::<u32>() {
                self.shot_cfg.auto_scroll_step = n.clamp(1, 20);
            }
            if let Ok(n) = self.shot_max_h_txt.trim().parse::<u32>() {
                self.shot_cfg.max_height = n.clamp(2000, 50000);
            }
            if let Ok(n) = self.shot_low_match_txt.trim().parse::<u32>() {
                self.shot_cfg.manual_low_match_limit = n.clamp(1, 20);
            }
            if let Err(e) = crate::plugins_config::replace_section(
                "shot",
                &self.shot_cfg.to_toml_section(),
            ) {
                errs.push(e);
            } else {
                need_restart = true;
            }
        }

        if errs.is_empty() {
            self.status = if need_restart {
                "已保存：万能输入已热重载，其他插件重启 QuickFile 生效".into()
            } else {
                "已保存并热重载".into()
            };
        } else {
            self.status = format!("保存失败：{}", errs.join("；"));
        }
    }
}

impl App for PluginSettingsApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let pal = pal_for(self.dark);
        let tabs = Tab::all();

        ui.container(
            cpui::Style::column()
                .w_fill()
                .h_fill()
                .bg(pal.canvas_bg),
        )
        .children(|ui| {
            // 顶部 Tab 栏
            ui.container(
                cpui::Style::row()
                    .w_fill()
                    .px(14)
                    .py(10)
                    .gap(6)
                    .items_center()
                    .bg(pal.card_bg)
                    .border(1.0, pal.divider),
            )
            .children(|ui| {
                for t in tabs {
                    let active = self.tab == t;
                    let clicked = if active {
                        ui.button(t.label()).primary().small().clicked()
                    } else {
                        ui.button(t.label()).ghost().small().clicked()
                    };
                    if clicked {
                        self.tab = t;
                    }
                }
            });

            // 中间滚动内容区
            ui.scroll().fill().px(14).py(12).gap(12.0).children(|ui| {
                match self.tab {
                    #[cfg(all(windows, feature = "plugin-input"))]
                    Tab::Input => self.render_input_tab(ui, pal),
                    #[cfg(all(windows, feature = "plugin-weather"))]
                    Tab::Weather => self.render_weather_tab(ui, pal),
                    #[cfg(all(windows, feature = "plugin-mail"))]
                    Tab::Mail => self.render_mail_tab(ui, pal),
                    #[cfg(all(windows, feature = "plugin-shot"))]
                    Tab::Shot => self.render_shot_tab(ui, pal),
                    Tab::Empty => {
                        ui.text("当前构建未启用任何插件").text_color(pal.text_muted);
                    }
                }
            });

            // 底部固定操作栏
            ui.container(
                cpui::Style::row()
                    .w_fill()
                    .px(14)
                    .py(10)
                    .gap(8)
                    .items_center()
                    .bg(pal.card_bg)
                    .border(1.0, pal.divider),
            )
            .children(|ui| {
                if ui.button("打开 config-plugins.toml").ghost().small().clicked() {
                    let p = crate::plugins_config::plugins_config_path();
                    shell_open(&p.to_string_lossy());
                }
                if ui.button("打开 data 目录").ghost().small().clicked() {
                    let p = crate::config::data_dir();
                    shell_open(&p.to_string_lossy());
                }
                ui.container(cpui::Style::row().w_fill()).children(|_| {});
                if !self.status.is_empty() {
                    ui.text(&self.status).text_size(11.5).text_color(pal.accent);
                }
                if ui.button("保存并生效").primary().small().clicked() {
                    self.save_all();
                }
            });
        });
    }
}

impl PluginSettingsApp {
    #[cfg(all(windows, feature = "plugin-input"))]
    fn render_input_tab(&mut self, ui: &mut Ui<'_>, pal: Pal) {
        section_card(ui, pal, "基础与外观", |ui| {
            row_item(ui, pal, "启用万能输入插件", "关闭后不再注册快捷键与菜单项", |ui| {
                let lbl = if self.input_cfg.enabled { "已启用" } else { "已禁用" };
                if (if self.input_cfg.enabled {
                    ui.button(lbl).primary().small()
                } else {
                    ui.button(lbl).outline().small()
                })
                .clicked()
                {
                    self.input_cfg.enabled = !self.input_cfg.enabled;
                }
            });
            row_item(ui, pal, "全局呼出快捷键", "如 alt+space / ctrl+shift+f（留空不注册）", |ui| {
                ui.text_input(&mut self.input_cfg.hotkey).w(150);
            });
            row_item(ui, pal, "主题", "跟随系统 / 浅色 / 深色", |ui| {
                for (m, lbl) in [(ThemeMode::Auto, "跟随"), (ThemeMode::Light, "浅色"), (ThemeMode::Dark, "深色")] {
                    let sel = self.input_cfg.theme == m;
                    if (if sel { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                        self.input_cfg.theme = m;
                    }
                }
            });
            row_item(ui, pal, "面板宽度 / 不透明度", "逻辑像素宽度（420-1200）与背景透明度（0.4-1.0）", |ui| {
                ui.text_input(&mut self.input_width_txt).w(68);
                ui.text_input(&mut self.input_opacity_txt).w(62);
            });
            row_item(ui, pal, "自定义边框颜色", "如 #C6CAD3，留空跟随主题", |ui| {
                ui.text_input(&mut self.input_cfg.border_color).placeholder("#C6CAD3").w(120);
            });
            row_item(ui, pal, "自动模式优先策略", "无规则命中时优先文件或网页", |ui| {
                for (m, lbl) in [(DefaultMode::Auto, "智能"), (DefaultMode::File, "优先文件"), (DefaultMode::Web, "优先网页")] {
                    let sel = self.input_cfg.default_mode == m;
                    if (if sel { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                        self.input_cfg.default_mode = m;
                    }
                }
            });
        });

        section_card(ui, pal, "工具快捷输入（单字符 + 空格切换）", |ui| {
            let chunk_size = 4;
            let len = self.input_shortcuts.len();
            let mut i = 0;
            while i < len {
                let end = (i + chunk_size).min(len);
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    for idx in i..end {
                        let lbl = self.input_shortcuts[idx].1;
                        ui.row().gap(4).items_center().children(|ui| {
                            ui.text(lbl).text_size(12.0).text_color(pal.text_primary).w(44);
                            ui.text_input(&mut self.input_shortcuts[idx].2).w(36);
                        });
                    }
                });
                i = end;
            }
        });

        section_card(ui, pal, "文件索引（Arke 只读 + 自建 index.bin）", |ui| {
            let (idx_st, idx_detail) = read_index_status_summary();
            let st_col = if idx_st == "索引中" {
                pal.accent
            } else if idx_st == "索引完成" {
                Color::hex(0x28CD41)
            } else {
                pal.text_muted
            };
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.container(cpui::Style::column().w_fill().gap(2)).children(|ui| {
                    ui.row().gap(6).items_center().children(|ui| {
                        ui.text("当前索引状态：").text_size(12.0).text_color(pal.text_primary);
                        ui.text(&idx_st).text_size(12.0).text_color(st_col);
                    });
                    ui.text(&idx_detail).text_size(11.0).text_color(pal.text_muted);
                });
                if ui.button("刷新状态").ghost().small().clicked() {}
            });
            row_item(ui, pal, "Arke 数据目录", "支持 ~ 与 %LOCALAPPDATA% 环境变量", |ui| {
                ui.text_input(&mut self.input_cfg.arke_data_dir).w(240);
            });
            let (arke_code, arke_msg) = inspect_arke_dir(&self.input_cfg.arke_data_dir);
            let arke_col = match arke_code {
                1 => Color::hex(0x28CD41),
                2 => Color::hex(0xFF3B30),
                _ => pal.text_muted,
            };
            ui.text(&arke_msg).text_size(11.0).text_color(arke_col);
            row_item(ui, pal, "自建索引盘符", "留空自动扫描全部本地盘符", |ui| {
                let all = self.input_all_drives.clone();
                for d in all {
                    let short = d.trim_end_matches('\\').to_string();
                    let sel = self.input_cfg.search_roots.iter().any(|x| x.eq_ignore_ascii_case(&d));
                    if (if sel { ui.button(&short).primary().small() } else { ui.button(&short).outline().small() }).clicked() {
                        if sel {
                            self.input_cfg.search_roots.retain(|x| !x.eq_ignore_ascii_case(&d));
                        } else {
                            self.input_cfg.search_roots.push(d);
                            self.input_cfg.search_roots.sort();
                        }
                    }
                }
            });
            row_item(ui, pal, "最大结果数 / 索引上限 / 自动重建(h)", "0 表示不限制 / 不自动重建", |ui| {
                ui.text_input(&mut self.input_max_results_txt).w(56);
                ui.text_input(&mut self.input_max_entries_txt).w(72);
                ui.text_input(&mut self.input_rebuild_hours_txt).w(48);
            });
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                let b1 = self.input_cfg.skip_build_dirs;
                if (if b1 { ui.button("跳过构建目录 ✓").primary().small() } else { ui.button("跳过构建目录").outline().small() }).clicked() {
                    self.input_cfg.skip_build_dirs = !b1;
                }
                let b2 = self.input_cfg.exclude_system_dirs;
                if (if b2 { ui.button("排除系统目录 ✓").primary().small() } else { ui.button("排除系统目录").outline().small() }).clicked() {
                    self.input_cfg.exclude_system_dirs = !b2;
                }
                ui.container(cpui::Style::row().w_fill()).children(|_| {});
                if ui.button("立即重建索引").primary().small().clicked() {
                    crate::plugins::input::notify_ipc(crate::plugins::input::WM_INPUT_REBUILD_INDEX);
                    self.status = "已向主进程发送重建索引指令".into();
                }
                if ui.button("清空自建索引").ghost().small().clicked() {
                    crate::plugins::input::notify_ipc(crate::plugins::input::WM_INPUT_CLEAR_INDEX);
                    self.status = "已向主进程发送清空索引指令".into();
                }
            });
            ui.text("自定义排除目录（每行一个）：").text_size(11.5).text_color(pal.text_muted);
            ui.container(cpui::Style::column().w_fill().h(68)).children(|ui| {
                ui.textarea(&mut self.input_exclude_dirs_txt).w_fill();
            });
        });

        section_card(ui, pal, "终端与翻译 API（可选）", |ui| {
            row_item(ui, pal, "终端命令 / 默认 SSH 用户", "终端留空优先 wt.exe", |ui| {
                ui.text_input(&mut self.input_cfg.terminal).placeholder("wt.exe").w(120);
                ui.text_input(&mut self.input_cfg.default_ssh_user).placeholder("root").w(90);
            });
            row_item(ui, pal, "PuTTY 路径", "留空使用系统 ssh", |ui| {
                ui.text_input(&mut self.input_cfg.putty_path).w(220);
            });
            row_item(ui, pal, "翻译最大字符数", "单次并发翻译上限", |ui| {
                ui.text_input(&mut self.input_tr_max_txt).w(80);
            });
            row_item(ui, pal, "火山翻译 AK / SK", "留空跳过", |ui| {
                ui.text_input(&mut self.input_cfg.translate.volc_access_key).placeholder("AK").w(140);
                ui.text_input(&mut self.input_cfg.translate.volc_secret_key).placeholder("SK").w(140);
            });
            row_item(ui, pal, "百度翻译 APP ID / 密钥", "留空跳过", |ui| {
                ui.text_input(&mut self.input_cfg.translate.baidu_app_id).placeholder("APP ID").w(140);
                ui.text_input(&mut self.input_cfg.translate.baidu_secret_key).placeholder("密钥").w(140);
            });
            row_item(ui, pal, "阿里云 AccessKey ID / Secret", "留空跳过", |ui| {
                ui.text_input(&mut self.input_cfg.translate.aliyun_access_key_id).placeholder("ID").w(140);
                ui.text_input(&mut self.input_cfg.translate.aliyun_access_key_secret).placeholder("Secret").w(140);
            });
        });
    }

    #[cfg(all(windows, feature = "plugin-weather"))]
    fn render_weather_tab(&mut self, ui: &mut Ui<'_>, pal: Pal) {
        section_card(ui, pal, "天气插件设置", |ui| {
            row_item(ui, pal, "启用天气插件", "重启 QuickFile 生效", |ui| {
                let lbl = if self.weather_cfg.enabled { "已启用" } else { "已禁用" };
                if (if self.weather_cfg.enabled { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                    self.weather_cfg.enabled = !self.weather_cfg.enabled;
                }
            });
            row_item(ui, pal, "标题 / 主题", "light 或 dark", |ui| {
                ui.text_input(&mut self.weather_cfg.title).w(120);
                for th in ["light", "dark"] {
                    let sel = self.weather_cfg.theme == th;
                    if (if sel { ui.button(th).primary().small() } else { ui.button(th).outline().small() }).clicked() {
                        self.weather_cfg.theme = th.to_string();
                    }
                }
            });
            row_item(ui, pal, "缓存(分钟) / API 超时(秒)", "天气接口刷新间隔", |ui| {
                ui.text_input(&mut self.weather_cache_min_txt).w(72);
                ui.text_input(&mut self.weather_timeout_txt).w(72);
            });
            row_item(ui, pal, "边距 / 卡片宽度 / 显示时钟", "桌面卡片尺寸", |ui| {
                ui.text_input(&mut self.weather_margin_txt).w(56);
                ui.text_input(&mut self.weather_width_txt).w(62);
                let lbl = if self.weather_cfg.show_clock { "时钟开" } else { "时钟关" };
                if (if self.weather_cfg.show_clock { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                    self.weather_cfg.show_clock = !self.weather_cfg.show_clock;
                }
            });
            row_item(ui, pal, "缓存文件名", "存放在 data 目录", |ui| {
                ui.text_input(&mut self.weather_cfg.cache_file).w(180);
            });
        });
        section_card(ui, pal, "城市列表（名称 / 纬度 / 经度）", |ui| {
            let mut remove_idx = None;
            for i in 0..self.weather_places_txt.len() {
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    ui.text_input(&mut self.weather_places_txt[i].0).placeholder("城市").w(120);
                    ui.text_input(&mut self.weather_places_txt[i].1).placeholder("纬度").w(100);
                    ui.text_input(&mut self.weather_places_txt[i].2).placeholder("经度").w(100);
                    if ui.button("删除").ghost().small().clicked() {
                        remove_idx = Some(i);
                    }
                });
            }
            if let Some(idx) = remove_idx {
                self.weather_places_txt.remove(idx);
            }
            if ui.button("+ 添加城市").outline().small().clicked() {
                self.weather_places_txt.push((String::new(), String::new(), String::new()));
            }
        });
    }

    #[cfg(all(windows, feature = "plugin-mail"))]
    fn render_mail_tab(&mut self, ui: &mut Ui<'_>, pal: Pal) {
        section_card(ui, pal, "邮箱验证码设置", |ui| {
            row_item(ui, pal, "启用邮箱验证码", "重启 QuickFile 生效", |ui| {
                let lbl = if self.mail_cfg.enabled { "已启用" } else { "已禁用" };
                if (if self.mail_cfg.enabled { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                    self.mail_cfg.enabled = !self.mail_cfg.enabled;
                }
            });
            row_item(ui, pal, "标题 / 快捷键 / 主题", "留空不注册快捷键", |ui| {
                ui.text_input(&mut self.mail_cfg.title).w(110);
                ui.text_input(&mut self.mail_cfg.hotkey).w(90);
                for th in ["light", "dark"] {
                    let sel = self.mail_cfg.theme == th;
                    if (if sel { ui.button(th).primary().small() } else { ui.button(th).outline().small() }).clicked() {
                        self.mail_cfg.theme = th.to_string();
                    }
                }
            });
            row_item(ui, pal, "轮询 / 等码间隔 / 等码超时（秒）", "轮询 0 表示关闭定时", |ui| {
                ui.text_input(&mut self.mail_poll_txt).w(56);
                ui.text_input(&mut self.mail_wait_int_txt).w(56);
                ui.text_input(&mut self.mail_wait_to_txt).w(62);
            });
            row_item(ui, pal, "边距 / 卡片宽度", "浮窗尺寸", |ui| {
                ui.text_input(&mut self.mail_margin_txt).w(60);
                ui.text_input(&mut self.mail_width_txt).w(66);
            });
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                for (flag, lbl) in [
                    (&mut self.mail_cfg.hotkey_auto_wait, "热键自动等码"),
                    (&mut self.mail_cfg.auto_copy, "自动复制"),
                    (&mut self.mail_cfg.show_on_code, "收到弹出"),
                    (&mut self.mail_cfg.topmost, "置顶"),
                ] {
                    if (if *flag { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                        *flag = !*flag;
                    }
                }
            });
            ui.text("全局自定义验证码正则（每行一条）：").text_size(11.5).text_color(pal.text_muted);
            ui.container(cpui::Style::column().w_fill().h(56)).children(|ui| {
                ui.textarea(&mut self.mail_patterns_txt).w_fill();
            });
        });

        section_card(ui, pal, "邮箱账号（[[mail.accounts]]）", |ui| {
            let mut remove_idx = None;
            for i in 0..self.mail_cfg.accounts.len() {
                ui.container(
                    cpui::Style::column()
                        .w_fill()
                        .p(8)
                        .gap(6)
                        .rounded(8)
                        .border(1.0, pal.divider),
                )
                .children(|ui| {
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.text_input(&mut self.mail_cfg.accounts[i].name).placeholder("名称").w(120);
                        ui.text_input(&mut self.mail_cfg.accounts[i].imap_host).placeholder("imap.qq.com").w(160);
                        ui.text_input(&mut self.mail_acc_ports[i]).placeholder("993").w(56);
                        let en = self.mail_cfg.accounts[i].enabled;
                        if (if en { ui.button("启用").primary().small() } else { ui.button("禁用").outline().small() }).clicked() {
                            self.mail_cfg.accounts[i].enabled = !en;
                        }
                        if ui.button("删除").ghost().small().clicked() {
                            remove_idx = Some(i);
                        }
                    });
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.text_input(&mut self.mail_cfg.accounts[i].username).placeholder("用户名").w(170);
                        ui.text_input(&mut self.mail_cfg.accounts[i].password).placeholder("授权码").w(150);
                        ui.text_input(&mut self.mail_cfg.accounts[i].mailbox).placeholder("INBOX").w(90);
                    });
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.text_input(&mut self.mail_acc_senders[i]).placeholder("发件人过滤（逗号分隔）").w_fill();
                        ui.text_input(&mut self.mail_acc_subjects[i]).placeholder("主题过滤（逗号分隔）").w_fill();
                    });
                });
            }
            if let Some(idx) = remove_idx {
                self.mail_cfg.accounts.remove(idx);
                self.mail_acc_ports.remove(idx);
                self.mail_acc_senders.remove(idx);
                self.mail_acc_subjects.remove(idx);
                self.mail_acc_patterns.remove(idx);
            }
            if ui.button("+ 添加邮箱账号").outline().small().clicked() {
                self.mail_cfg.accounts.push(MailAccount::default());
                self.mail_acc_ports.push("993".into());
                self.mail_acc_senders.push(String::new());
                self.mail_acc_subjects.push(String::new());
                self.mail_acc_patterns.push(String::new());
            }
        });
    }

    #[cfg(all(windows, feature = "plugin-shot"))]
    fn render_shot_tab(&mut self, ui: &mut Ui<'_>, pal: Pal) {
        section_card(ui, pal, "截图与录屏设置", |ui| {
            row_item(ui, pal, "启用截图插件", "重启 QuickFile 生效", |ui| {
                let lbl = if self.shot_cfg.enabled { "已启用" } else { "已禁用" };
                if (if self.shot_cfg.enabled { ui.button(lbl).primary().small() } else { ui.button(lbl).outline().small() }).clicked() {
                    self.shot_cfg.enabled = !self.shot_cfg.enabled;
                }
            });
            row_item(ui, pal, "全局快捷键", "留空不注册", |ui| {
                ui.text_input(&mut self.shot_cfg.hotkey).w(150);
            });
            row_item(ui, pal, "保存目录", "支持 ~ 与环境变量", |ui| {
                ui.text_input(&mut self.shot_cfg.save_dir).w(240);
            });
            row_item(ui, pal, "另存为目录", "留空默认使用保存目录", |ui| {
                ui.text_input(&mut self.shot_cfg.save_as_dir).w(240);
            });
            row_item(ui, pal, "默认保存格式", "PNG 或 JPEG 质量", |ui| {
                for fmt in SaveFormat::ALL {
                    let sel = self.shot_cfg.save_format == fmt;
                    if (if sel { ui.button(fmt.label()).primary().small() } else { ui.button(fmt.label()).outline().small() }).clicked() {
                        self.shot_cfg.save_format = fmt;
                    }
                }
            });
            row_item(ui, pal, "滚动格数 / 最大高度 / 低匹配阈值", "长截图参数", |ui| {
                ui.text_input(&mut self.shot_scroll_step_txt).w(52);
                ui.text_input(&mut self.shot_max_h_txt).w(72);
                ui.text_input(&mut self.shot_low_match_txt).w(52);
            });
            row_item(ui, pal, "百度 OCR API Key", "两项均填才启用 OCR", |ui| {
                ui.text_input(&mut self.shot_cfg.ocr_api_key_bd).w(240);
            });
            row_item(ui, pal, "百度 OCR Secret Key", "留空不启用", |ui| {
                ui.text_input(&mut self.shot_cfg.ocr_secret_key_bd).w(240);
            });
        });
    }
}

fn section_card(ui: &mut Ui<'_>, pal: Pal, title: &str, body: impl FnOnce(&mut Ui<'_>)) {
    ui.container(
        cpui::Style::column()
            .w_fill()
            .p(12)
            .gap(8)
            .rounded(10)
            .bg(pal.card_bg)
            .border(1.0, pal.card_border),
    )
    .children(|ui| {
        ui.text(title).text_size(13.0).text_color(pal.text_primary);
        body(ui);
    });
}

fn row_item(
    ui: &mut Ui<'_>,
    pal: Pal,
    title: &str,
    desc: &str,
    right: impl FnOnce(&mut Ui<'_>),
) {
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.container(cpui::Style::column().w_fill().gap(2)).children(|ui| {
            ui.text(title).text_size(12.5).text_color(pal.text_primary);
            if !desc.is_empty() {
                ui.text(desc).text_size(11.0).text_color(pal.text_muted);
            }
        });
        ui.row().gap(6).items_center().children(right);
    });
}

#[cfg(any(all(windows, feature = "plugin-mail")))]
fn split_lines(s: &str) -> Vec<String> {
    s.lines()
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

#[cfg(any(all(windows, feature = "plugin-mail")))]
fn split_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

fn shell_open(target: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let t: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                t.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

#[cfg(all(windows, feature = "plugin-input"))]
fn inspect_arke_dir(raw: &str) -> (u8, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (
            0,
            "留空则使用本地自建 data\\input\\index.bin（Arke 默认在 ~\\AppData\\Local\\Arke）".to_string(),
        );
    }
    let dir = crate::plugins::input::config::expand_user_path(trimmed);
    if !dir.is_dir() {
        return (2, "无效：目录不存在，请检查路径是否正确".to_string());
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (2, "无效：无法读取该目录（权限不足或路径异常）".to_string());
    };
    let mut bins = 0usize;
    let mut deltas = 0usize;
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.starts_with("index") && name.ends_with(".bin") {
            bins += 1;
        } else if name.starts_with("index") && name.ends_with(".delta") {
            deltas += 1;
        }
    }
    if bins == 0 {
        (2, "无效：目录存在，但未找到 index*.bin 索引文件".to_string())
    } else if deltas > 0 {
        (1, format!("有效：识别到 {bins} 个主索引（.bin），{deltas} 个增量（.delta）"))
    } else {
        (1, format!("有效：识别到 {bins} 个主索引（.bin）"))
    }
}

#[cfg(all(windows, feature = "plugin-input"))]
fn read_index_status_summary() -> (String, String) {
    let dir = crate::plugins::input::config::data_dir();
    let status_path = dir.join("index_status.json");
    if let Ok(text) = std::fs::read_to_string(&status_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            let st = v.get("status").and_then(|x| x.as_str()).unwrap_or("未知").to_string();
            let source = v.get("source").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let entries = v.get("entries").and_then(|x| x.as_u64()).unwrap_or(0);
            let bytes = v.get("bytes").and_then(|x| x.as_u64()).unwrap_or(0);
            let pruned = v.get("pruned_dirs").and_then(|x| x.as_u64()).unwrap_or(0);
            let elapsed_ms = v.get("elapsed_ms").and_then(|x| x.as_u64()).unwrap_or(0);
            let updated_at = v.get("updated_at").and_then(|x| x.as_i64()).unwrap_or(0);
            let mb = bytes as f64 / (1024.0 * 1024.0);
            let ts = format_unix_cst_short(updated_at);
            let dur = if elapsed_ms >= 1000 {
                format!("{:.2}s", elapsed_ms as f64 / 1000.0)
            } else if elapsed_ms > 0 {
                format!("{elapsed_ms}ms")
            } else {
                String::new()
            };
            let detail = if st == "索引中" {
                "正在后台扫描构建 data\\input\\index.bin...".to_string()
            } else if entries > 0 {
                let mut parts = Vec::new();
                if !source.is_empty() {
                    parts.push(format!("来源：{source}"));
                }
                parts.push(format!("{entries} 项"));
                parts.push(format!("{mb:.1} MB"));
                if !dur.is_empty() {
                    parts.push(format!("耗时 {dur}"));
                }
                if pruned > 0 {
                    parts.push(format!("剪枝 {pruned} 目录"));
                }
                if !ts.is_empty() {
                    parts.push(ts);
                }
                parts.join(" · ")
            } else {
                "暂无索引文件".to_string()
            };
            return (st, detail);
        }
    }
    let bin = dir.join("index.bin");
    if let Ok(meta) = std::fs::metadata(&bin) {
        let mb = meta.len() as f64 / (1024.0 * 1024.0);
        let ts = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format_unix_cst_short(d.as_secs() as i64))
            .unwrap_or_default();
        return ("索引完成".to_string(), format!("{mb:.1} MB · {ts}"));
    }
    ("未建索引".to_string(), "暂无自建索引文件".to_string())
}

#[cfg(all(windows, feature = "plugin-input"))]
fn format_unix_cst_short(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    let cst = secs + 8 * 3600;
    let days = cst.div_euclid(86_400);
    let sod = cst.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

#[cfg(all(windows, feature = "plugin-input"))]
fn available_drives() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26 {
        if (mask & (1 << i)) != 0 {
            out.push(format!("{}:\\", (b'A' + i as u8) as char));
        }
    }
    out
}

fn system_dark() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
        };
        let subkey: Vec<u16> =
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
        let value: Vec<u16> = "AppsUseLightTheme"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut data: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                &mut data as *mut u32 as *mut _,
                &mut size,
            )
        };
        status == 0 && data == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}
