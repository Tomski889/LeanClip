//! Finding monitors, open game windows and audio devices.

use windows::core::{BOOL, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Media::Audio::{eCapture, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
};

use crate::config::Config;
use crate::util::from_wide;

pub struct AudioDev {
    pub id: String,
    pub name: String,
}

/// Active audio endpoints. COM must be initialised on this thread.
pub fn audio_devices(render: bool) -> Vec<AudioDev> {
    let mut out = Vec::new();
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(col) = en.EnumAudioEndpoints(if render { eRender } else { eCapture }, DEVICE_STATE_ACTIVE) else { return out };
        let n = col.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(dev) = col.Item(i) else { continue };
            let Ok(idp) = dev.GetId() else { continue };
            let id = idp.to_string().unwrap_or_default();
            CoTaskMemFree(Some(idp.0 as _));
            let name = dev
                .OpenPropertyStore(STGM_READ)
                .and_then(|ps| ps.GetValue(&PKEY_Device_FriendlyName))
                .map(|v| v.to_string())
                .unwrap_or_else(|_| id.clone());
            out.push(AudioDev { id, name });
        }
    }
    out
}

/// The endpoint id that "default" means right now.
pub fn default_audio_id(render: bool) -> Option<String> {
    unsafe {
        let en = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let d = en.GetDefaultAudioEndpoint(if render { eRender } else { eCapture }, windows::Win32::Media::Audio::eConsole).ok()?;
        let p = d.GetId().ok()?;
        let id = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        id
    }
}

pub struct MonitorDesc {
    pub hmon: isize,
    pub device: String,
    pub primary: bool,
    pub w: i32,
    pub h: i32,
}

pub fn monitors() -> Vec<MonitorDesc> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<MonitorDesc>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            let r = mi.monitorInfo.rcMonitor;
            v.push(MonitorDesc {
                hmon: h.0 as isize,
                device: from_wide(&mi.szDevice),
                primary: mi.monitorInfo.dwFlags & 1 != 0,
                w: r.right - r.left,
                h: r.bottom - r.top,
            });
        }
        BOOL(1)
    }
    let mut v: Vec<MonitorDesc> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn monitor_label(m: &MonitorDesc) -> String {
    let num: String = m.device.chars().filter(|c| c.is_ascii_digit()).collect();
    format!("Monitor {}{} - {}x{}", num, if m.primary { " (primary)" } else { "" }, m.w, m.h)
}

pub struct WinDesc {
    pub hwnd: isize,
    pub exe: String,
    /// Full path of the exe.
    pub path: String,
    pub is_game: bool,
    pub area: i64,
    /// Minimized: listed in Settings, but never recorded (it shows nothing).
    pub minimized: bool,
}

/// Full exe path of the process that owns a window.
pub fn exe_path(hwnd: HWND) -> Option<String> {
    exe_of(hwnd).map(|e| e.2)
}

/// (pid, exe name, full path)
/// Full exe path of a process.
pub fn pid_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn exe_of(hwnd: HWND) -> Option<(u32, String, String)> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let full = pid_path(pid)?;
    Some((pid, full.rsplit('\\').next().unwrap_or(&full).to_string(), full.clone()))
}

/// Visible top-level windows that could be captured; games first.
pub fn windows(cfg: &Config) -> Vec<WinDesc> {
    let (games, hidden) = (cfg.game_list(), cfg.hidden_list());
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<(isize, u32)>);
        v.push((h.0 as isize, 0));
        BOOL(1)
    }
    let mut raw: Vec<(isize, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut raw as *mut _ as isize));
    }
    let me = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    for (h, _) in raw {
        let hwnd = HWND(h as _);
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                continue;
            }
            let minimized = IsIconic(hwnd).as_bool();
            if GetWindow(hwnd, GW_OWNER).map(|o| !o.0.is_null()).unwrap_or(false) {
                continue;
            }
            if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32) & WS_EX_TOOLWINDOW.0 != 0 {
                continue;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as _, 4).is_ok() && cloaked != 0 {
                continue;
            }
            let tl = GetWindowTextLengthW(hwnd);
            if tl <= 0 {
                continue;
            }
            let mut buf = vec![0u16; tl as usize + 1];
            GetWindowTextW(hwnd, &mut buf);
            let title = from_wide(&buf);
            let Some((pid, exe, path)) = exe_of(hwnd) else { continue };
            if pid == me || exe.eq_ignore_ascii_case("explorer.exe") && title == "Program Manager" {
                continue;
            }
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
            if area < 200 * 150 && !minimized {
                continue;
            }
            let is_game = crate::gameinfo::looks_like_game(&path, &exe, hwnd, &games, &hidden);
            out.push(WinDesc { hwnd: h, exe, path, is_game, area: if minimized { 0 } else { area }, minimized });
        }
    }
    out.sort_by(|a, b| b.is_game.cmp(&a.is_game).then(b.area.cmp(&a.area)));
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Monitor { hmon: isize, label: String },
    Window { hwnd: isize, exe: String },
    Idle,
}

impl Target {
    pub fn short_name(&self) -> String {
        match self {
            Target::Monitor { label, .. } => label.clone(),
            Target::Window { exe, .. } => exe.trim_end_matches(".exe").trim_end_matches(".EXE").to_string(),
            Target::Idle => "idle".into(),
        }
    }
}

pub fn primary_monitor() -> Target {
    let ms = monitors();
    let h = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let label = ms.iter().find(|m| m.hmon == h.0 as isize).map(monitor_label).unwrap_or_else(|| "Primary monitor".into());
    Target::Monitor { hmon: h.0 as isize, label }
}

/// Work out what to record right now from the settings.
pub fn resolve(cfg: &Config) -> Target {
    let fallback = || if cfg.only_games { Target::Idle } else { primary_monitor() };
    if cfg.target == "auto" {
        let ws = windows(cfg);
        return match ws.into_iter().find(|w| w.is_game && !w.minimized) {
            Some(w) => Target::Window { hwnd: w.hwnd, exe: w.exe },
            None => fallback(),
        };
    }
    if let Some(exe) = cfg.target.strip_prefix("window:") {
        let ws = windows(cfg);
        return match ws.into_iter().filter(|w| !w.minimized && w.exe.eq_ignore_ascii_case(exe)).max_by_key(|w| w.area) {
            Some(w) => Target::Window { hwnd: w.hwnd, exe: w.exe },
            None => fallback(),
        };
    }
    if let Some(dev) = cfg.target.strip_prefix("monitor:") {
        if let Some(m) = monitors().into_iter().find(|m| m.device == dev) {
            return Target::Monitor { hmon: m.hmon, label: monitor_label(&m) };
        }
    }
    primary_monitor()
}

/// Name of the GPU LeanClip encodes on (adapter 0, same as the capture device)
/// and the vendor's encoder technology.
pub fn gpu_name() -> Option<(String, &'static str)> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let d = f.EnumAdapters1(0).ok()?.GetDesc1().ok()?;
        let tech = match d.VendorId {
            0x10DE => "NVENC",
            0x1002 => "AMD AMF",
            0x8086 => "Intel Quick Sync",
            _ => "hardware encoder",
        };
        Some((from_wide(&d.Description), tech))
    }
}
