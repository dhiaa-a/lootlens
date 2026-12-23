//! Shared helpers: one monotonic clock (QPC) for every thread, and app paths.

use std::path::PathBuf;
use std::sync::OnceLock;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

static FREQ: OnceLock<f64> = OnceLock::new();

pub fn qpc_freq() -> f64 {
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1) as f64
    })
}

pub fn qpc_now() -> i64 {
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    c
}

/// Seconds on the QPC clock. Frame timestamps from DXGI use the same clock.
pub fn now_s() -> f64 {
    qpc_now() as f64 / qpc_freq()
}

pub fn qpc_to_s(q: i64) -> f64 {
    q as f64 / qpc_freq()
}

pub fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn app_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    home.unwrap_or_else(|| PathBuf::from(".")).join(".lootlens")
}

/// Minimal file+stdout logger (no extra dependency).
pub fn init_logging() {
    struct L(parking_lot::Mutex<Option<std::fs::File>>);
    impl log::Log for L {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Info
        }
        fn log(&self, r: &log::Record) {
            if !self.enabled(r.metadata()) {
                return;
            }
            let line = format!("{:.3} {} {}: {}", unix_now() % 100000.0, r.level(), r.target(), r.args());
            println!("{line}");
            if let Some(f) = self.0.lock().as_mut() {
                use std::io::Write;
                let _ = writeln!(f, "{line}");
            }
        }
        fn flush(&self) {}
    }
    let dir = app_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("lootlens-rs.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5_000_000) {
        let _ = std::fs::rename(&path, dir.join("lootlens-rs.old.log"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok();
    let logger: &'static L = Box::leak(Box::new(L(parking_lot::Mutex::new(file))));
    let _ = log::set_logger(logger).map(|()| log::set_max_level(log::LevelFilter::Info));
    // a crash should leave a line in the log, not just vanish
    std::panic::set_hook(Box::new(|info| {
        log::error!("PANIC: {info}");
    }));
}
