//! "Watch on your phone": a tiny web page of your clips, served on your home network.
//! Off by default. The address carries a random key, the page can only list, play and
//! rename .mp4 files in the clips folder, and files stream from disk (nothing is held in RAM).

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PORT: u16 = 47815;
const MAX_CONN: usize = 12;

static SERVER: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static CONNS: AtomicUsize = AtomicUsize::new(0);

/// A new random key (10 characters, about 50 bits).
pub fn new_key() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let abc = b"abcdefghjkmnpqrstuvwxyz23456789"; // no look-alikes (i l 1 0 o)
    (0..10).map(|_| {
        let c = abc[(n % abc.len() as u64) as usize] as char;
        n /= abc.len() as u64;
        c
    })
    .collect()
}

/// This PC's address on the home network (no packet is sent; connect only picks a route).
pub fn local_ip() -> Option<String> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.168.0.1:80").or_else(|_| s.connect("8.8.8.8:80")).ok()?;
    Some(s.local_addr().ok()?.ip().to_string())
}

pub fn link(key: &str) -> String {
    format!("http://{}:{}/{}", local_ip().unwrap_or_else(|| "this-pc".into()), PORT, key)
}

pub fn stop() {
    if let Some(flag) = SERVER.lock().unwrap().take() {
        flag.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], PORT).into(), Duration::from_millis(300)); // wake accept()
    }
}

/// Start (or restart) serving `folder`. Returns false if the port is taken.
pub fn start(folder: &str, key: &str) -> bool {
    stop();
    let Ok(l) = TcpListener::bind(("0.0.0.0", PORT)) else { return false };
    let flag = Arc::new(AtomicBool::new(false));
    *SERVER.lock().unwrap() = Some(flag.clone());
    let (folder, key) = (PathBuf::from(folder), key.to_string());
    let _ = std::thread::Builder::new().name("phone".into()).stack_size(64 * 1024).spawn(move || {
        for s in l.incoming() {
            if flag.load(Ordering::SeqCst) {
                break;
            }
            let Ok(s) = s else { continue };
            if CONNS.load(Ordering::SeqCst) >= MAX_CONN {
                continue; // dropped
            }
            CONNS.fetch_add(1, Ordering::SeqCst);
            let (folder, key) = (folder.clone(), key.clone());
            let ok = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
                let _ = serve(s, &folder, &key);
                CONNS.fetch_sub(1, Ordering::SeqCst);
            });
            if ok.is_err() {
                CONNS.fetch_sub(1, Ordering::SeqCst);
            }
        }
    });
    true
}

fn serve(s: TcpStream, folder: &Path, key: &str) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(15)))?;
    s.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut r = BufReader::new(s.try_clone()?);
    let mut w = s;
    loop {
        // One request (keep-alive: phones fetch video in many range requests).
        let mut line = String::new();
        if r.by_ref().take(4096).read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut range = None;
        let mut close = false;
        let mut body = 0u64;
        loop {
            let mut h = String::new();
            if r.by_ref().take(4096).read_line(&mut h)? == 0 {
                return Ok(());
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            let lower = h.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("range: bytes=") {
                range = Some(v.to_string());
            } else if let Some(v) = lower.strip_prefix("content-length:") {
                body = v.trim().parse().unwrap_or(0);
            } else if lower == "connection: close" {
                close = true;
            }
        }
        let mut parts = line.split_whitespace();
        let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let head = method == "HEAD";
        if body > 0 {
            std::io::copy(&mut r.by_ref().take(body.min(4096)), &mut std::io::sink())?; // no request needs a body
        }
        if method == "POST" {
            rename(&mut w, folder, key, target)?;
        } else if method != "GET" && !head {
            reply(&mut w, "405 Method Not Allowed", "text/plain", b"", head)?;
        } else {
            route(&mut w, folder, key, target, range.as_deref(), head)?;
        }
        if close {
            return Ok(());
        }
    }
}

/// POST /key/r/<clip>?to=<new name>
fn rename(w: &mut TcpStream, folder: &Path, key: &str, target: &str) -> std::io::Result<()> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let old = path.strip_prefix('/').and_then(|p| p.strip_prefix(key)).and_then(|p| p.strip_prefix("/r/"));
    let to = query.strip_prefix("to=").and_then(|v| unescape(&v.replace('+', " ")));
    let (Some(p), Some(to)) = (old.and_then(|o| clip_path(folder, o)), to) else {
        return reply(w, "404 Not Found", "text/plain", b"not found", false);
    };
    match crate::util::rename_clip(&p, &to) {
        Ok(_) => reply(w, "200 OK", "text/plain", b"ok", false),
        Err(e) => reply(w, "409 Conflict", "text/plain; charset=utf-8", e.as_bytes(), false),
    }
}

fn route(w: &mut TcpStream, folder: &Path, key: &str, target: &str, range: Option<&str>, head: bool) -> std::io::Result<()> {
    let path = target.split('?').next().unwrap_or("");
    let rest = path.strip_prefix('/').and_then(|p| p.strip_prefix(key));
    match rest {
        Some("") => {
            // Relative links need the trailing slash.
            let loc = format!("HTTP/1.1 302 Found\r\nLocation: /{key}/\r\nContent-Length: 0\r\n\r\n");
            w.write_all(loc.as_bytes())
        }
        Some("/") => reply(w, "200 OK", "text/html; charset=utf-8", page(folder).as_bytes(), head),
        Some(v) if v.starts_with("/v/") => match clip_path(folder, &v[3..]) {
            Some(p) => send_file(w, &p, range, head),
            None => reply(w, "404 Not Found", "text/plain", b"not found", head),
        },
        _ => reply(w, "404 Not Found", "text/plain", b"not found", head),
    }
}

/// Only a plain .mp4 file name directly in the clips folder: no folders, no "..".
fn clip_path(folder: &Path, enc: &str) -> Option<PathBuf> {
    let name = unescape(enc)?;
    let bad = name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.');
    let mp4 = Path::new(&name).extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4"));
    if bad || !mp4 {
        return None;
    }
    let p = folder.join(&name);
    p.is_file().then_some(p)
}

fn send_file(w: &mut TcpStream, p: &Path, range: Option<&str>, head: bool) -> std::io::Result<()> {
    let mut f = std::fs::File::open(p)?;
    let size = f.metadata()?.len();
    let (start, end) = match range.and_then(|r| parse_range(r, size)) {
        Some(se) => se,
        None if range.is_some() => {
            let h = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\n\r\n");
            return w.write_all(h.as_bytes());
        }
        None => (0, size.saturating_sub(1)),
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    let status = if range.is_some() { format!("206 Partial Content\r\nContent-Range: bytes {start}-{end}/{size}") } else { "200 OK".into() };
    let h = format!("HTTP/1.1 {status}\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\nCache-Control: no-store\r\n\r\n");
    w.write_all(h.as_bytes())?;
    if !head && len > 0 {
        f.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut f.take(len), w)?;
    }
    Ok(())
}

/// "a-b", "a-" or "-n" (last n bytes) into an inclusive byte range.
fn parse_range(r: &str, size: u64) -> Option<(u64, u64)> {
    let (a, b) = r.split(',').next()?.trim().split_once('-')?;
    let (s, e) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: u64 = n.parse().ok()?;
            (size.checked_sub(n.min(size))?, size.checked_sub(1)?)
        }
        (a, "") => (a.parse().ok()?, size.checked_sub(1)?),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.min(size.checked_sub(1)?)),
    };
    (s <= e && e < size).then_some((s, e))
}

fn reply(w: &mut TcpStream, status: &str, ctype: &str, body: &[u8], head: bool) -> std::io::Result<()> {
    let h = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n", body.len());
    w.write_all(h.as_bytes())?;
    if !head {
        w.write_all(body)?;
    }
    Ok(())
}

fn page(folder: &Path) -> String {
    let mut clips: Vec<(std::time::SystemTime, String, u64)> = std::fs::read_dir(folder)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let m = e.metadata().ok()?;
                    let mp4 = Path::new(&name).extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4"));
                    (m.is_file() && mp4).then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), name, m.len()))
                })
                .collect()
        })
        .unwrap_or_default();
    clips.sort_by(|a, b| b.0.cmp(&a.0));
    let total = clips.len();
    clips.truncate(100);
    let mut s = String::from(concat!(
        "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'>",
        "<title>LeanClip</title><style>body{margin:0;background:#0b1118;color:#e6edf3;font:15px system-ui,sans-serif}",
        "h1{font-size:18px;margin:16px}p{margin:0 16px 12px;color:#8b98a5}.c{margin:0 12px 18px;background:#141c26;border-radius:12px;overflow:hidden}",
        "video{width:100%;display:block;background:#000;aspect-ratio:16/9}.n{padding:10px 12px;display:flex;gap:10px;align-items:center}",
        ".n span{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}a,button{color:#2fd6c4;text-decoration:none;font-weight:600}",
        "button{background:none;border:0;font-size:15px;padding:0}</style>",
        "<script>async function ren(f,old){const n=prompt('New name for this clip',old);if(n===null||n.trim()===''||n===old)return;",
        "const r=await fetch('r/'+f+'?to='+encodeURIComponent(n),{method:'POST'});if(r.ok)location.reload();else alert(await r.text())}</script>",
        "</head><body><h1>LeanClip</h1>"
    ));
    s += &format!("<p>{total} clip{}{}</p>", if total == 1 { "" } else { "s" }, if total > 100 { ", newest 100 shown" } else { "" });
    for (_, name, len) in &clips {
        let (u, h) = (escape_url(name), escape_html(name));
        s += &format!(
            "<div class=c><video controls playsinline preload=metadata src='v/{u}#t=0.1'></video><div class=n><span>{h} \u{00B7} {:.0} MB</span><button onclick=\"ren('{u}','{stem}')\">Rename</button><a href='v/{u}' download='{h}'>Save</a></div></div>",
            *len as f64 / 1e6,
            stem = escape_js(name.strip_suffix(".mp4").or_else(|| name.strip_suffix(".MP4")).unwrap_or(name))
        );
    }
    s + "</body></html>"
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\'', "&#39;").replace('"', "&quot;")
}

/// For a name inside a '...' JS string inside a "..." HTML attribute.
fn escape_js(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || " -_.()".contains(c) { c.to_string() } else { c.encode_utf16(&mut [0; 2]).iter().map(|u| format!("\\u{u:04x}")).collect() })
        .collect()
}

fn escape_url(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(s.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("0-", 100), Some((0, 99)));
        assert_eq!(parse_range("10-19", 100), Some((10, 19)));
        assert_eq!(parse_range("90-500", 100), Some((90, 99)));
        assert_eq!(parse_range("-10", 100), Some((90, 99)));
        assert_eq!(parse_range("100-", 100), None);
        assert_eq!(parse_range("5-2", 100), None);
    }

    #[test]
    fn only_clips_in_the_folder() {
        let d = std::env::temp_dir().join("leanclip_phone_test");
        let _ = std::fs::create_dir_all(&d);
        std::fs::write(d.join("a b.mp4"), b"x").unwrap();
        std::fs::write(d.join("secret.txt"), b"x").unwrap();
        assert!(clip_path(&d, &escape_url("a b.mp4")).is_some());
        assert!(clip_path(&d, "secret.txt").is_none());
        assert!(clip_path(&d, "..%5Cx.mp4").is_none());
        assert!(clip_path(&d, "..%2F..%2Fx.mp4").is_none());
        assert!(clip_path(&d, "C%3A%5Cx.mp4").is_none());
        assert_eq!(new_key().len(), 10);
        let _ = std::fs::remove_dir_all(&d);
    }
}
