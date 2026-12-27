//! Line logger: human-readable text or one JSON object per line.
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};

static LEVEL: AtomicU8 = AtomicU8::new(1);
static JSON: AtomicU8 = AtomicU8::new(0);

pub fn init(level: &str, json: bool) {
    LEVEL.store(match level { "debug" => 0, "warn" => 2, "error" => 3, _ => 1 }, Ordering::Relaxed);
    JSON.store(json as u8, Ordering::Relaxed);
}
/// The last lines, for the admin panel.
static RECENT: parking_lot::Mutex<std::collections::VecDeque<(u64, &'static str, String)>> = parking_lot::Mutex::new(std::collections::VecDeque::new());
pub fn recent() -> Vec<(u64, &'static str, String)> {
    RECENT.lock().iter().rev().cloned().collect()
}
fn write(level: u8, name: &'static str, scope: &str, msg: &str) {
    if level < LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let t = crate::util::now_ms();
    {
        let mut r = RECENT.lock();
        if r.len() == 300 {
            r.pop_front();
        }
        r.push_back((t, name, format!("[{scope}] {}", msg.chars().take(500).collect::<String>())));
    }
    let line = if JSON.load(Ordering::Relaxed) == 1 {
        serde_json::json!({ "time": t, "level": name, "scope": scope, "msg": msg }).to_string()
    } else {
        let s = t / 1000 % 86400;
        format!("{:02}:{:02}:{:02}.{:03} {:<5} [{scope}] {}", s / 3600, s / 60 % 60, s % 60, t % 1000, name, msg.replace('\n', "\\n"))
    };
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}
pub fn debug(scope: &str, msg: &str) {
    write(0, "debug", scope, msg)
}
pub fn info(scope: &str, msg: &str) {
    write(1, "info", scope, msg)
}
pub fn warn(scope: &str, msg: &str) {
    write(2, "warn", scope, msg)
}
pub fn error(scope: &str, msg: &str) {
    write(3, "error", scope, msg)
}
