//! 天气卡片 UI 绘制（由 cpui::Offscreen 离屏渲染）。

use std::collections::BTreeMap;
use std::time::Duration;

use cpui::{App, Color, Font, FontWeight, Painter, Rect, Ui};

use super::config::{Cache, WeatherConfig, city_key};
use super::weather::{Fetch, clock_seconds, hash_key, sun_times, today_now, weather_name};
use crate::log;
use crate::win::shared_sys_stats;

const SHADOW_PAD: f32 = 32.0;
const PAD_X: f32 = 12.0;
const PAD_TOP: f32 = 9.0;
const PAD_BOTTOM: f32 = 10.0;
const TOP_GAP: f32 = 6.0;
const DAY_GAP: f32 = 14.0;
const TOP_ROW_H: f32 = 18.0;
const DAY_H: f32 = 51.0;
const SUN_H: f32 = 20.0;
const ROW_H: f32 = 17.0;

const C_PLACE: Color = Color { r: 0.184, g: 0.235, b: 0.204, a: 0.9 };
const C_BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.9 };
const C_COND: Color = Color { r: 0.133, g: 0.188, b: 0.165, a: 0.9 };
const C_NOTE: Color = Color { r: 0.239, g: 0.298, b: 0.267, a: 0.9 };
const C_CARD: Color = Color { r: 250.0 / 255.0, g: 247.0 / 255.0, b: 240.0 / 255.0, a: 0.45 };
const C_LINE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.378 };
const C_SHADOW: Color = Color { r: 18.0 / 255.0, g: 40.0 / 255.0, b: 36.0 / 255.0, a: 0.108 };

// 深色配色
const D_PLACE: Color = Color { r: 0.68, g: 0.72, b: 0.78, a: 0.95 };
const D_TEXT: Color = Color { r: 0.95, g: 0.95, b: 0.97, a: 0.96 };
const D_COND: Color = Color { r: 0.80, g: 0.84, b: 0.90, a: 0.95 };
const D_NOTE: Color = Color { r: 0.65, g: 0.68, b: 0.74, a: 0.92 };
const D_CARD: Color = Color { r: 26.0 / 255.0, g: 26.0 / 255.0, b: 32.0 / 255.0, a: 0.74 };
const D_LINE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.14 };
const D_SHADOW: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.24 };

pub struct WeatherApp {
    cfg: WeatherConfig,
    cache: Cache,
    fetch: Fetch,
    error_note: bool,
    inflight: BTreeMap<usize, u64>,
    retry_at: BTreeMap<usize, u64>,
    sun_cache: Option<(i64, i32, String)>,
}

impl WeatherApp {
    pub fn new(cfg: WeatherConfig) -> Self {
        let cache = Cache::load(&cfg.cache_path());
        let fetch = Fetch::new(Duration::from_secs_f64(cfg.api_timeout_secs));
        Self {
            cfg,
            cache,
            fetch,
            error_note: false,
            inflight: BTreeMap::new(),
            retry_at: BTreeMap::new(),
            sun_cache: None,
        }
    }

    pub fn set_wake_fn(&self, wake: impl Fn() + Send + Sync + 'static) {
        self.fetch.set_waker(wake);
    }

    pub fn card_size(cfg: &WeatherConfig) -> (f32, f32) {
        let h = card_height(cfg) + SHADOW_PAD * 2.0;
        let w = cfg.card_width + SHADOW_PAD * 2.0;
        (w, h)
    }

    fn drain_replies(&mut self) {
        while let Ok((key, result)) = self.fetch.rx.try_recv() {
            self.inflight.remove(&key);
            match result {
                Ok(report) => {
                    if Fetch::apply(&mut self.cache, &self.cfg.places, key, report) {
                        self.cache.save(&self.cfg.cache_path());
                        self.error_note = false;
                        log::info("[weather] 天气缓存已更新");
                    }
                }
                Err(e) => {
                    self.retry_at.insert(key, now_ms() + 300_000);
                    self.error_note = true;
                    log::warn(format!("[weather] 天气更新失败：{e}"));
                }
            }
        }
    }

    fn refresh_if_needed(&mut self) {
        let now = now_ms();
        let max_age = (self.cfg.cache_minutes * 60_000.0) as u64;
        for place in &self.cfg.places {
            let key = city_key(place);
            let hash = hash_key(&key);
            if self.inflight.contains_key(&hash)
                || self.retry_at.get(&hash).is_some_and(|&t| now < t)
            {
                continue;
            }
            let stale = self
                .cache
                .reports
                .get(&key)
                .map(|r| now.saturating_sub(r.fetched_at) >= max_age)
                .unwrap_or(true);
            if stale {
                self.inflight.insert(hash, now);
                self.fetch.fetch(&key, place.lat, place.lon);
            }
        }
        let timeout_ms = (self.cfg.api_timeout_secs * 1000.0) as u64 + 5_000;
        self.inflight.retain(|_, at| now.saturating_sub(*at) < timeout_ms);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn screen_position(card_w: f32, _card_h: f32, margin: f32) -> (f32, f32) {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let dpi = GetDpiForSystem().max(96);
        let scale = dpi as f32 / 96.0;
        let sw = GetSystemMetricsForDpi(SM_CXSCREEN, dpi) as f32 / scale;
        let sh = GetSystemMetricsForDpi(SM_CYSCREEN, dpi) as f32 / scale;
        let x = sw - margin - card_w - SHADOW_PAD;
        let y = margin - SHADOW_PAD;
        let _ = (sh, _card_h);
        (x.round(), y.round())
    }
}

fn card_height(cfg: &WeatherConfig) -> f32 {
    let mut y = PAD_TOP + TOP_ROW_H + TOP_GAP + DAY_H;
    y += 5.0 + 1.0 + 5.0 + SUN_H;
    let others = cfg.places.len().saturating_sub(1);
    if others > 0 {
        y += 7.0 + 1.0 + 6.0 + others as f32 * ROW_H + (others as f32 - 1.0) * 3.0;
    }
    y + PAD_BOTTOM
}

impl App for WeatherApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.drain_replies();
        self.refresh_if_needed();

        let now = now_ms();
        let tz = self
            .cfg
            .places
            .first()
            .and_then(|pl| self.cache.reports.get(&city_key(pl)))
            .map(|r| r.utc_offset)
            .unwrap_or(8 * 3600);
        let local_day = ((now as i64 / 1000) + tz as i64).div_euclid(86_400);
        let sun_stale = self
            .sun_cache
            .as_ref()
            .is_none_or(|(d, cached_tz, _)| *d != local_day || *cached_tz != tz);
        if sun_stale {
            if let Some(pl) = self.cfg.places.first() {
                if let Some(t) = sun_times(now, pl.lat, pl.lon, tz) {
                    let text = if let Some(polar) = t.polar {
                        if polar == "整日不落" { format!("☀️ {polar}") } else { format!("🌙 {polar}") }
                    } else {
                        format!("☀️ {}  🌙 {}", t.rise, t.set)
                    };
                    self.sun_cache = Some((local_day, tz, text));
                }
            }
        }

        let (w, h) = Self::card_size(&self.cfg);
        let cfg = &self.cfg;
        let cache = &self.cache;
        let error_note = self.error_note;
        let sun_text = self.sun_cache.as_ref().map(|(_, _, s)| s.as_str());
        let sys_stats = shared_sys_stats();
        ui.canvas(cpui::Sizing::Fixed(w), cpui::Sizing::Fixed(h))
            .paint(move |p| draw(cfg, cache, p, now, error_note, sun_text, sys_stats));
    }
}

fn draw(
    cfg: &WeatherConfig,
    cache: &Cache,
    p: &mut Painter<'_>,
    now: u64,
    error_note: bool,
    sun_text: Option<&str>,
    sys_stats: (u8, u8),
) {
    let (cw, ch) = (cfg.card_width, card_height(cfg));
    let card = Rect::new(SHADOW_PAD, SHADOW_PAD, cw, ch);
    let inner_right = card.x + cw - PAD_X;

    let dark = cfg.theme == "dark";
    let (c_place, c_text, c_cond, c_note, c_card, c_line, c_shadow) = if dark {
        (D_PLACE, D_TEXT, D_COND, D_NOTE, D_CARD, D_LINE, D_SHADOW)
    } else {
        (C_PLACE, C_BLACK, C_COND, C_NOTE, C_CARD, C_LINE, C_SHADOW)
    };

    for i in (1..=6).rev() {
        let spread = i as f32 * 4.0;
        p.rounded(
            Rect::new(
                card.x - spread,
                card.y - spread + spread * 0.33,
                card.w + spread * 2.0,
                card.h + spread * 2.0,
            ),
            14.0 + spread,
            c_shadow.alpha(c_shadow.a * (1.0 - i as f32 / 7.0) / 3.0),
        );
    }
    p.rounded(card, 14.0, c_card);

    let f_place = Font::ui(12.0).weight(FontWeight::SEMIBOLD);
    let f_label = Font::ui(11.0).weight(FontWeight::LIGHT);
    let f_cond = Font::ui(12.0).weight(FontWeight::SEMIBOLD);
    let f_text = Font::ui(12.0);
    let f_clock = Font::ui(15.0).weight(FontWeight::SEMIBOLD);

    let main = cfg.places.first();
    let report = main.and_then(|pl| cache.reports.get(&city_key(pl)));
    let tz = report.map(|r| r.utc_offset).unwrap_or(8 * 3600);
    let mut y = card.y + PAD_TOP;

    let place_name = main.map(|pl| pl.name.as_str()).unwrap_or("未知城市");
    p.text(f_place, (card.x + PAD_X, y), place_name, c_place);

    // 右上角系统总 CPU 与内存占用率胶囊标签。
    let (cpu, mem) = sys_stats;
    let f_pill = Font::ui(10.5).weight(FontWeight::MEDIUM);
    let pill_bg = if dark {
        Color { r: 1.0, g: 1.0, b: 1.0, a: 0.14 }
    } else {
        Color { r: 0.0, g: 0.0, b: 0.0, a: 0.24 }
    };
    let pill_fg = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.94 };
    let cpu_txt = format!("CPU {cpu}%");
    let mem_txt = format!("内存 {mem}%");
    let pad_h = 7.0;
    let pill_h = 17.0;
    let mem_w = p.measure(f_pill, &mem_txt) + pad_h * 2.0;
    let cpu_w = p.measure(f_pill, &cpu_txt) + pad_h * 2.0;
    let mem_x = inner_right - mem_w;
    let cpu_x = mem_x - 5.0 - cpu_w;
    let pill_y = y - 1.0;
    p.rounded(Rect::new(cpu_x, pill_y, cpu_w, pill_h), pill_h / 2.0, pill_bg);
    p.text(f_pill, (cpu_x + pad_h, pill_y + 2.0), &cpu_txt, pill_fg);
    p.rounded(Rect::new(mem_x, pill_y, mem_w, pill_h), pill_h / 2.0, pill_bg);
    p.text(f_pill, (mem_x + pad_h, pill_y + 2.0), &mem_txt, pill_fg);

    y += TOP_ROW_H + TOP_GAP;

    let (code, temp, lo, hi) = report.map(today_now).unwrap_or((None, None, None, None));
    let daily = report.map(|r| r.daily_code.as_slice()).unwrap_or(&[]);
    let dmax = report.map(|r| r.daily_max.as_slice()).unwrap_or(&[]);
    let dmin = report.map(|r| r.daily_min.as_slice()).unwrap_or(&[]);
    let labels = ["今天", "明天", "后天"];
    let ndays = labels.len().min(daily.len().max(if report.is_some() { 1 } else { 0 }));
    let mut widths = [40.0f32; 3];
    let mut conds = [String::new(), String::new(), String::new()];
    let mut temps = [String::new(), String::new(), String::new()];
    for i in 0..ndays {
        let (c, t) = if i == 0 {
            (
                code.unwrap_or_else(|| daily.first().copied().unwrap_or(0)),
                temp.map(|v| format!("{v}°"))
                    .or_else(|| match (lo, hi) {
                        (Some(a), Some(b)) => Some(format!("{a} / {b}°")),
                        _ => None,
                    })
                    .unwrap_or_else(|| "—".into()),
            )
        } else {
            let c = daily.get(i).copied().unwrap_or(0);
            let t = match (dmin.get(i), dmax.get(i)) {
                (Some(a), Some(b)) => format!("{} / {}°", a.round() as i32, b.round() as i32),
                _ => "—".into(),
            };
            (c, t)
        };
        conds[i] = weather_name(c).to_string();
        temps[i] = t;
        widths[i] = widths[i]
            .max(p.measure(f_cond, &conds[i]))
            .max(p.measure(f_text, &temps[i]));
    }
    if ndays == 0 && error_note {
        p.text(f_text, (card.x + PAD_X, y + 2.0), "暂时连不上天气服务", c_note);
    }
    let mut dx = card.x + PAD_X;
    for i in 0..ndays {
        let cx = dx + widths[i] / 2.0;
        text_center(p, f_label, labels[i], cx, y, c_text);
        text_center(p, f_cond, &conds[i], cx, y + 16.0, c_cond);
        text_center(p, f_text, &temps[i], cx, y + 34.0, c_text);
        dx += widths[i] + DAY_GAP;
    }
    y += DAY_H;

    y += 5.0;
    p.line((card.x + PAD_X, y), (inner_right, y), 1.0, c_line);
    y += 1.0 + 5.0;
    if cfg.show_clock {
        p.text(f_clock, (card.x + PAD_X, y), clock_seconds(now, tz), c_text);
    }
    if let Some(sun) = sun_text {
        text_right(p, f_text, sun, inner_right, y + 2.0, c_text);
    }
    y += SUN_H;

    if cfg.places.len() > 1 {
        y += 7.0;
        p.line((card.x + PAD_X, y), (inner_right, y), 1.0, c_line);
        y += 1.0 + 6.0;
        for pl in &cfg.places[1..] {
            let r = cache.reports.get(&city_key(pl));
            let c = r.and_then(|r| r.weather_code.or_else(|| r.daily_code.first().copied()));
            let t = r.and_then(|r| r.temperature.or_else(|| r.daily_max.first().copied()));
            let cond = c.map(weather_name).unwrap_or("—");
            let temp = t.map(|v| format!("{}°", v.round() as i32)).unwrap_or_else(|| "—".into());
            let tw = p.measure(f_text, &temp).max(32.0);
            p.text(f_text, (card.x + PAD_X, y), &pl.name, c_text);
            text_right(p, f_cond, cond, inner_right - tw - 8.0, y, c_cond);
            text_right(p, f_text, &temp, inner_right, y, c_text);
            y += ROW_H + 3.0;
        }
    }
}

fn text_right(p: &mut Painter<'_>, font: Font, text: &str, x_right: f32, y: f32, color: Color) {
    let w = p.measure(font, text);
    p.text(font, (x_right - w, y), text, color);
}

fn text_center(p: &mut Painter<'_>, font: Font, text: &str, cx: f32, y: f32, color: Color) {
    let w = p.measure(font, text);
    p.text(font, (cx - w / 2.0, y), text, color);
}
