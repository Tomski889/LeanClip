use std::io::Write;
use std::sync::Mutex;
use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Current time on the shared clock, in 100 ns units.
pub fn now_100ns() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let f = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe { let _ = QueryPerformanceFrequency(&mut f); }
        f.max(1)
    });
    let mut c = 0i64;
    unsafe { let _ = QueryPerformanceCounter(&mut c); }
    ((c as i128 * 10_000_000) / f as i128) as i64
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

pub fn app_dir() -> std::path::PathBuf {
    let base = std::env::var_os("APPDATA").map(std::path::PathBuf::from).unwrap_or_else(|| ".".into());
    let d = base.join("LeanClip");
    let _ = std::fs::create_dir_all(&d);
    d
}

static LOG: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

/// Tiny log in %APPDATA%\LeanClip\log.txt (truncated each start).
pub fn log(msg: &str) {
    let m = LOG.get_or_init(|| Mutex::new(std::fs::File::create(app_dir().join("log.txt")).ok()));
    if let Ok(mut g) = m.lock() {
        if let Some(f) = g.as_mut() {
            let t = now_100ns() / 10_000;
            let _ = writeln!(f, "[{t} ms] {msg}");
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::util::log(&format!($($a)*)) };
}
