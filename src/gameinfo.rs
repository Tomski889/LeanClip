//! Which windows are games, their friendly names, and their logos (the exe's
//! icon). Logos are cached on disk in %APPDATA%\LeanClip\icons as raw 48x48
//! BGRA, keyed by the exe name without ".exe" (the same name clip files start
//! with), so the clips page can show them even when the game isn't running.
//! Nothing here stays in RAM.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, DrawIconEx, GetWindowRect, DI_NORMAL, HICON, ICONINFO};

use crate::util::{app_dir, wide};

pub const ICON: i32 = 48;

/// Launchers, overlays, browsers, chat and tools: never offered as a game.
const NOT_GAMES: &[&str] = &[
    "steam.exe", "steamwebhelper.exe", "medal.exe", "medalencoder.exe", "epicgameslauncher.exe", "epicwebhelper.exe",
    "upc.exe", "ubisoftconnect.exe", "uplaywebcore.exe", "eadesktop.exe", "eabackgroundservice.exe", "origin.exe",
    "battle.net.exe", "galaxyclient.exe", "oculusclient.exe", "ovrserver_x64.exe", "oculusdash.exe", "metahorizonlink.exe",
    "discord.exe", "discordptb.exe", "discordcanary.exe", "claude.exe", "explorer.exe", "chrome.exe", "msedge.exe",
    "firefox.exe", "opera.exe", "opera_gx.exe", "brave.exe", "vivaldi.exe", "obs64.exe", "obs32.exe", "leanclip.exe",
    "spotify.exe", "code.exe", "windowsterminal.exe", "applicationframehost.exe", "systemsettings.exe",
    "textinputhost.exe", "taskmgr.exe", "nvidia app.exe", "nvidia overlay.exe", "teams.exe", "ms-teams.exe",
    "whatsapp.exe", "telegram.exe", "slack.exe", "vlc.exe", "mpc-hc64.exe", "wmplayer.exe", "video.ui.exe",
];

/// Launcher folders that Game Bar sometimes files as games.
const NOT_GAME_DIRS: &[&str] = &["\\meta horizon\\support\\", "\\oculus\\support\\"];

/// Files that sit next to a game's exe: Unity, Unreal, Steam and Epic runtimes.
const ENGINE_FILES: &[&str] = &["UnityPlayer.dll", "GameAssembly.dll", "steam_api64.dll", "steam_api.dll", "EOSSDK-Win64-Shipping.dll", "galaxy64.dll"];

/// Exe paths Game Bar has recognised as games (HKCU\System\GameConfigStore\Children),
/// re-read at most once a minute.
fn game_bar_games() -> HashSet<String> {
    static CACHE: Mutex<Option<(std::time::Instant, HashSet<String>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((t, set)) = c.as_ref() {
        if t.elapsed().as_secs() < 60 {
            return set.clone();
        }
    }
    let mut set = HashSet::new();
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, windows::core::w!("System\\GameConfigStore\\Children"), None, KEY_READ, &mut root).is_ok() {
            for i in 0.. {
                let mut name = [0u16; 128];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(root, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                    break;
                }
                let mut buf = [0u16; 520];
                let mut bytes = (buf.len() * 2) as u32;
                let sub = PCWSTR(name.as_ptr());
                if RegGetValueW(root, sub, windows::core::w!("MatchedExeFullPath"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut bytes)).is_ok() {
                    let n = (bytes as usize / 2).saturating_sub(1).min(buf.len());
                    set.insert(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_ascii_lowercase());
                }
            }
            let _ = RegCloseKey(root);
        }
    }
    *c = Some((std::time::Instant::now(), set.clone()));
    set
}

/// A game engine or store runtime next to the exe (cached per path; this runs every 2 s).
fn has_engine_files(path: &str) -> bool {
    static CACHE: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    let map = c.get_or_insert_with(HashMap::new);
    if let Some(&v) = map.get(path) {
        return v;
    }
    let dir = Path::new(path).parent();
    let stem = Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let v = dir.map(|d| ENGINE_FILES.iter().any(|f| d.join(f).exists()) || d.join(format!("{stem}_Data")).is_dir()).unwrap_or(false)
        || path.to_ascii_lowercase().ends_with("-win64-shipping.exe");
    if map.len() > 512 {
        map.clear();
    }
    map.insert(path.to_string(), v);
    v
}

/// Folders games get installed into by their stores.
const GAME_DIRS: &[&str] = &[
    "\\steamapps\\common\\", "\\epic games\\", "\\ubisoft game launcher\\games\\", "\\ea games\\", "\\gog galaxy\\games\\",
    "\\gog games\\", "\\oculus\\software\\", "\\meta horizon\\software\\", "\\xboxgames\\", "\\riot games\\",
    "\\battle.net\\games\\",
];

/// `known`: the user's "Game programs" (always a game); `hidden`: never shown.
pub fn looks_like_game(path: &str, exe: &str, hwnd: HWND, known: &[String], hidden: &[String]) -> bool {
    let exe_l = exe.to_ascii_lowercase();
    if hidden.iter().any(|h| *h == exe_l) {
        return false;
    }
    if known.iter().any(|k| *k == exe_l) {
        return true;
    }
    let p = path.to_ascii_lowercase();
    if NOT_GAMES.contains(&exe_l.as_str()) || NOT_GAME_DIRS.iter().any(|d| p.contains(d)) {
        return false;
    }
    if GAME_DIRS.iter().any(|d| p.contains(d)) || game_bar_games().contains(&p) || has_engine_files(path) {
        return true;
    }
    // Fullscreen or borderless-fullscreen, and not part of Windows itself.
    !p.starts_with("c:\\windows\\") && covers_monitor(hwnd)
}

fn covers_monitor(hwnd: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        if mon.is_invalid() {
            return false;
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

/// Names for programs whose own description is missing or unhelpful.
pub fn known_name(stem: &str) -> Option<&'static str> {
    Some(match stem {
        "echovr" => "EchoVR",
        "ovrserver_x64" => "Meta Link",
        "oculusdash" => "Oculus Dash",
        "oculusclient" | "client" => "Meta Horizon",
        "spotify" => "Spotify",
        "chrome" => "Chrome",
        "msedge" | "msedgewebview2" => "Edge",
        "firefox" => "Firefox",
        "opera" | "opera_gx" => "Opera",
        "brave" => "Brave",
        "discord" | "discordptb" | "discordcanary" => "Discord",
        "vlc" => "VLC",
        "applemusic" => "Apple Music",
        "itunes" => "iTunes",
        "steamwebhelper" | "steam" => "Steam",
        "ts3client_win64" | "teamspeak" => "TeamSpeak",
        "medal" => "Medal",
        "claude" => "Claude",
        "rainbowsix" | "rainbowsix_be" | "rainbowsix_vulkan" => "Rainbow Six Siege",
        _ => return None,
    })
}

/// The name to show for a program: a known name, else the exe's description,
/// else the exe name with a capital letter.
pub fn display_name(exe: &str, path: Option<&str>) -> String {
    let stem = key(exe);
    if let Some(n) = known_name(&stem) {
        return n.into();
    }
    if let Some(n) = path.and_then(friendly_name) {
        return n;
    }
    let s = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_else(|| "App".into())
}

/// "Tom Clancy's Rainbow Six Siege" from the exe's FileDescription (or ProductName).
pub fn friendly_name(path: &str) -> Option<String> {
    unsafe {
        let pw = wide(path);
        let size = GetFileVersionInfoSizeW(PCWSTR(pw.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(pw.as_ptr()), None, size, data.as_mut_ptr() as _).ok()?;
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        let mut langs = vec![(0x0409u16, 0x04b0u16)];
        if VerQueryValueW(data.as_ptr() as _, PCWSTR(wide("\\VarFileInfo\\Translation").as_ptr()), &mut p, &mut len).as_bool() && len >= 4 {
            let t = std::slice::from_raw_parts(p as *const u16, len as usize / 2);
            langs = t.chunks(2).map(|c| (c[0], c[1])).chain(langs).collect();
        }
        for key in ["FileDescription", "ProductName"] {
            for (lang, cp) in &langs {
                let q = wide(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}"));
                if VerQueryValueW(data.as_ptr() as _, PCWSTR(q.as_ptr()), &mut p, &mut len).as_bool() && len > 1 {
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, len as usize)).trim_end_matches('\0').trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
        }
        None
    }
}

fn dir() -> PathBuf {
    let d = app_dir().join("icons");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// "RainbowSix.exe" / "RainbowSix" -> "rainbowsix", the cache key.
pub fn key(name: &str) -> String {
    let l = name.to_ascii_lowercase();
    l.strip_suffix(".exe").unwrap_or(&l).to_string()
}

/// Save the exe's logo and name to the cache unless already there.
pub fn cache(path: &str, exe: &str) {
    let file = dir().join(format!("{}.icon", key(exe)));
    // The name is rewritten every time, so better names reach old caches.
    let _ = std::fs::write(dir().join(format!("{}.name", key(exe))), display_name(exe, Some(path)));
    if file.exists() {
        return;
    }
    if let Some(px) = extract(path) {
        let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
        let _ = std::fs::write(&file, bytes);
    }
}

/// Cached logo: 48x48 premultiplied BGRA, or None.
pub fn load(name: &str) -> Option<Vec<u32>> {
    let b = std::fs::read(dir().join(format!("{}.icon", key(name)))).ok()?;
    (b.len() == (ICON * ICON * 4) as usize).then(|| b.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// Cached friendly name, or None.
pub fn name(exe: &str) -> Option<String> {
    std::fs::read_to_string(dir().join(format!("{}.name", key(exe)))).ok().filter(|s| !s.trim().is_empty())
}

/// Draw the exe's largest icon at 48x48 on black and on white; the difference
/// gives exact alpha even for old icons without an alpha channel.
fn extract(path: &str) -> Option<Vec<u32>> {
    unsafe {
        let pw = wide(path);
        let mut large = HICON::default();
        SHDefExtractIconW(PCWSTR(pw.as_ptr()), 0, 0, Some(&mut large), None, ICON as u32).ok().ok()?;
        if large.is_invalid() {
            return None;
        }
        let draw = |bg: u32| -> Option<Vec<u32>> {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: ICON, biHeight: -ICON, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let px = std::slice::from_raw_parts_mut(bits as *mut u32, (ICON * ICON) as usize);
            px.fill(bg);
            let _ = DrawIconEx(dc, 0, 0, large, ICON, ICON, 0, None, DI_NORMAL);
            let out = px.to_vec();
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bmp.into());
            Some(out)
        };
        let (black, white) = (draw(0), draw(0x00ff_ffff));
        let _ = DestroyIcon(large);
        let (black, white) = (black?, white?);
        Some(
            black
                .iter()
                .zip(&white)
                .map(|(&b, &w)| {
                    // white - black = (1 - a) * 255 per channel; black = premultiplied colour.
                    let a = 255 - (((w >> 8) & 255) as i32 - ((b >> 8) & 255) as i32).clamp(0, 255) as u32;
                    (a << 24) | (b & 0x00ff_ffff)
                })
                .collect(),
        )
    }
}

/// An HICON from cached pixels (for the settings list); the caller destroys it.
pub fn hicon(px: &[u32]) -> Option<HICON> {
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: ICON, biHeight: -ICON, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        let mask = CreateBitmap(ICON, ICON, 1, 1, None);
        let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let h = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchers_are_not_games_but_store_folders_are() {
        let h = HWND::default();
        assert!(!looks_like_game("C:\\Program Files (x86)\\Steam\\steam.exe", "steam.exe", h, &[], &[]));
        assert!(!looks_like_game("C:\\x\\Medal.exe", "Medal.exe", h, &[], &[]));
        assert!(looks_like_game("D:\\SteamLibrary\\steamapps\\common\\Game\\game.exe", "game.exe", h, &[], &[]));
        assert!(looks_like_game("C:\\x\\echovr.exe", "echovr.exe", h, &["echovr.exe".into()], &[]));
        assert!(!looks_like_game("D:\\SteamLibrary\\steamapps\\common\\Game\\game.exe", "game.exe", h, &[], &["game.exe".into()]));
        assert_eq!(key("RainbowSix.exe"), "rainbowsix");
        assert_eq!(display_name("OVRServer_x64.exe", None), "Meta Link");
        assert_eq!(display_name("echovr.exe", None), "EchoVR");
        assert_eq!(display_name("mygame.exe", None), "Mygame");
        assert!(!looks_like_game("C:\\Program Files\\Meta Horizon\\Support\\oculus-client\\Client.exe", "Client.exe", h, &[], &[]));
    }
}
