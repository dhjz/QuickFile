//! 日志追加到 exe 同目录 data\app.log（GUI 子系统没有 stdout）。

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::data_dir;

static LOCK: Mutex<()> = Mutex::new(());

pub fn log(level: &str, msg: impl std::fmt::Display) {
    let line = format!("[{}] [{}] {}\n", now_hms(), level, msg);
    let _ = LOCK.lock().map(|_| {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(data_dir().join("app.log")) {
            let _ = f.write_all(line.as_bytes());
        }
    });
}

pub fn info(msg: impl std::fmt::Display) { log("INFO", msg); }
#[allow(dead_code)]
pub fn warn(msg: impl std::fmt::Display) { log("WARN", msg); }
pub fn error(msg: impl std::fmt::Display) { log("ERROR", msg); }

fn now_hms() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (_, _, _, h, m) = crate::fs::local_datetime(secs);
    format!("{:02}:{:02}:{:02}", h, m, secs % 60)
}
