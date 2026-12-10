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

/// Rename a clip in its own folder. `new` is the name the user typed (".mp4" optional).
/// Characters Windows doesn't allow become "_"; an existing file is never replaced.
pub fn rename_clip(path: &std::path::Path, new: &str) -> Result<std::path::PathBuf, String> {
    let mut name: String = new.trim().chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".mp4") {
        name.truncate(name.len() - 4);
    }
    let name = name.trim_end_matches(['.', ' ']).chars().take(150).collect::<String>();
    const RESERVED: [&str; 22] = ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"];
    if name.is_empty() || name.starts_with('.') || RESERVED.iter().any(|r| r.eq_ignore_ascii_case(&name)) {
        return Err("That name can't be used.".into());
    }
    let dir = path.parent().ok_or("No folder.")?;
    let to = dir.join(format!("{name}.mp4"));
    if to == path {
        return Ok(to);
    }
    let same_file = to.to_string_lossy().eq_ignore_ascii_case(&path.to_string_lossy()); // only the case changes
    if to.exists() && !same_file {
        return Err("A clip with that name already exists.".into());
    }
    std::fs::rename(path, &to).map_err(|e| format!("Couldn't rename it: {e}"))?;
    Ok(to)
}

#[test]
fn rename_clip_is_safe() {
    let d = std::env::temp_dir().join("leanclip_rename_test");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let a = d.join("a.mp4");
    std::fs::write(&a, b"x").unwrap();
    std::fs::write(d.join("taken.mp4"), b"y").unwrap();
    assert!(rename_clip(&a, "taken").is_err());
    assert!(rename_clip(&a, "  ").is_err());
    assert!(rename_clip(&a, "nul").is_err());
    assert!(rename_clip(&a, "..\\x").is_err());
    let b = rename_clip(&a, "a\\b/c.mp4").unwrap();
    assert_eq!(b, d.join("a_b_c.mp4"));
    let c = rename_clip(&b, "Nice shot!").unwrap();
    assert_eq!(c, d.join("Nice shot!.mp4"));
    assert!(c.exists() && std::fs::read(d.join("taken.mp4")).unwrap() == b"y");
    let _ = std::fs::remove_dir_all(&d);
}
