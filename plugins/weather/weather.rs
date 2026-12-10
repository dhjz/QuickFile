//! Open-Meteo 取数 + 日出日落计算 + WMO 天气码。

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use serde_json::Value;

use super::config::{Cache, Place, Report, city_key};
use crate::log;

enum Work {
    Waker(Box<dyn Fn() + Send + Sync>),
    Job(String, f64, f64),
}

pub struct Fetch {
    tx: Sender<Work>,
    pub rx: Receiver<(usize, Result<Report, String>)>,
}

impl Fetch {
    pub fn new(timeout: Duration) -> Self {
        let (tx, work_rx) = channel::<Work>();
        let (reply_tx, rx) = channel::<(usize, Result<Report, String>)>();
        std::thread::spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .provider(ureq::tls::TlsProvider::NativeTls)
                        .build(),
                )
                .build()
                .into();
            let mut waker: Option<Box<dyn Fn() + Send + Sync>> = None;
            for work in work_rx {
                let (key, lat, lon) = match work {
                    Work::Waker(w) => {
                        waker = Some(w);
                        continue;
                    }
                    Work::Job(key, lat, lon) => (key, lat, lon),
                };
                let url = format!(
                    "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}\
                     &current=temperature_2m,weather_code,wind_speed_10m\
                     &daily=weather_code,temperature_2m_max,temperature_2m_min\
                     &timezone=auto&forecast_days=3"
                );
                log::info(format!("[weather] 天气请求：{key}"));
                let result = get_json(&agent, &url).and_then(|v| parse_report(&v));
                if let Err(ref e) = result {
                    log::error(format!("[weather] 天气失败：{key} -> {e}"));
                }
                if reply_tx.send((hash_key(&key), result)).is_err() {
                    break;
                }
                if let Some(waker) = &waker {
                    waker();
                }
            }
        });
        Self { tx, rx }
    }

    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        let _ = self.tx.send(Work::Waker(Box::new(waker)));
    }

    pub fn fetch(&self, key: &str, lat: f64, lon: f64) {
        let _ = self.tx.send(Work::Job(key.to_string(), lat, lon));
    }

    pub fn apply(cache: &mut Cache, places: &[Place], key_hash: usize, report: Report) -> bool {
        for place in places {
            if hash_key(&city_key(place)) == key_hash {
                cache.reports.insert(city_key(place), report);
                return true;
            }
        }
        false
    }
}

pub fn hash_key(s: &str) -> usize {
    let mut h = 0xcbf29ce484222325usize;
    for b in s.bytes() {
        h ^= b as usize;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn get_json(agent: &ureq::Agent, url: &str) -> Result<Value, String> {
    let mut resp = agent.get(url).call().map_err(|e| format!("请求失败：{e}"))?;
    let text = resp.body_mut().read_to_string().map_err(|e| format!("读取失败：{e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("响应不是 JSON：{e}"))
}

fn parse_report(v: &Value) -> Result<Report, String> {
    let cur = v.get("current").ok_or("响应里没有 current")?;
    let daily = v.get("daily").ok_or("响应里没有 daily")?;
    let num = |v: &Value, k: &str| -> Option<f64> { v.get(k).and_then(|x| x.as_f64()) };
    let code = |v: &Value, k: &str| -> Option<i32> { v.get(k).and_then(|x| x.as_i64()).map(|n| n as i32) };
    Ok(Report {
        temperature: num(cur, "temperature_2m"),
        weather_code: code(cur, "weather_code"),
        wind_speed: num(cur, "wind_speed_10m"),
        daily_code: daily
            .get("weather_code")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_i64().map(|n| n as i32)).collect())
            .unwrap_or_default(),
        daily_max: daily
            .get("temperature_2m_max")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default(),
        daily_min: daily
            .get("temperature_2m_min")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default(),
        utc_offset: v.get("utc_offset_seconds").and_then(|x| x.as_i64()).unwrap_or(8 * 3600) as i32,
        fetched_at: now_ms(),
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn weather_name(code: i32) -> &'static str {
    match code {
        0 => "晴",
        1 | 2 => "多云",
        3 => "阴",
        45 | 48 => "雾",
        51 | 53 | 55 => "毛毛雨",
        56 | 57 => "冻雨",
        61 => "小雨",
        63 => "中雨",
        65 => "大雨",
        66 | 67 => "冻雨",
        71 => "小雪",
        73 => "中雪",
        75 => "大雪",
        77 => "雪",
        80 | 81 => "阵雨",
        82 => "强阵雨",
        85 | 86 => "阵雪",
        95 | 96 | 99 => "雷雨",
        _ => "多云",
    }
}

pub struct SunTimes {
    pub polar: Option<&'static str>,
    pub rise: String,
    pub set: String,
}

const RAD: f64 = std::f64::consts::PI / 180.0;
const DAY_MS: f64 = 86_400_000.0;
const J1970: f64 = 2_440_588.0;
const J2000: f64 = 2_451_545.0;
const OBLIQUITY: f64 = RAD * 23.4397;
const HORIZON: f64 = -0.833 * RAD;

fn to_julian(ms: u64) -> f64 { ms as f64 / DAY_MS - 0.5 + J1970 }
fn from_julian(j: f64) -> u64 { ((j + 0.5 - J1970) * DAY_MS) as u64 }

struct Solar { n: f64, m: f64, l: f64, lw: f64, dec: f64, noon: f64 }

fn solar(date_ms: u64, lon: f64) -> Solar {
    let lw = -lon * RAD;
    let j = to_julian(date_ms);
    let n = (j - J2000 - 0.0009 - lw / (2.0 * std::f64::consts::PI)).round();
    let ds = 0.0009 + lw / (2.0 * std::f64::consts::PI) + n;
    let m = RAD * (357.5291 + 0.98560028 * ds);
    let c = RAD * (1.9148 * m.sin() + 0.02 * (2.0 * m).sin() + 0.0003 * (3.0 * m).sin());
    let l = m + c + RAD * 102.9372 + std::f64::consts::PI;
    let dec = (OBLIQUITY.sin() * l.sin()).asin();
    let noon = J2000 + ds + 0.0053 * m.sin() - 0.0069 * (2.0 * l).sin();
    Solar { n, m, l, lw, dec, noon }
}

pub fn sun_times(date_ms: u64, lat: f64, lon: f64, utc_offset: i32) -> Option<SunTimes> {
    if !lat.is_finite() || !lon.is_finite() || lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    let phi = lat * RAD;
    let s = solar(date_ms, lon);
    let cos_h = (HORIZON.sin() - phi.sin() * s.dec.sin()) / (phi.cos() * s.dec.cos());
    if cos_h >= 1.0 {
        return Some(SunTimes { polar: Some("整日不亮"), rise: String::new(), set: String::new() });
    }
    if cos_h <= -1.0 {
        return Some(SunTimes { polar: Some("整日不落"), rise: String::new(), set: String::new() });
    }
    let h = cos_h.acos();
    let set = J2000 + (0.0009 + (h + s.lw) / (2.0 * std::f64::consts::PI) + s.n)
        + 0.0053 * s.m.sin() - 0.0069 * (2.0 * s.l).sin();
    let rise = 2.0 * s.noon - set;
    Some(SunTimes {
        polar: None,
        rise: clock_local(from_julian(rise), utc_offset),
        set: clock_local(from_julian(set), utc_offset),
    })
}

pub fn clock_local(ms: u64, utc_offset: i32) -> String {
    let secs = (ms as i64 / 1000) + utc_offset as i64;
    let day_secs = secs.rem_euclid(86_400);
    format!("{:02}:{:02}", day_secs / 3600, (day_secs % 3600) / 60)
}

pub fn clock_seconds(ms: u64, utc_offset: i32) -> String {
    let secs = (ms as i64 / 1000) + utc_offset as i64;
    let day_secs = secs.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", day_secs / 3600, (day_secs % 3600) / 60, day_secs % 60)
}

pub fn today_now(r: &Report) -> (Option<i32>, Option<i32>, Option<i32>, Option<i32>) {
    let code = r.weather_code.or_else(|| r.daily_code.first().copied());
    let temp = r.temperature.map(|t| t.round() as i32);
    let lo = r.daily_min.first().map(|t| t.round() as i32);
    let hi = r.daily_max.first().map(|t| t.round() as i32);
    (code, temp, lo, hi)
}
