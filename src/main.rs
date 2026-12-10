#![windows_subsystem = "windows"]
//! LeanClip: a tiny instant-replay clipper. Tray icon only; the hotkey saves
//! the last N seconds to MP4.

mod aac;
mod audio;
mod config;
mod devices;
mod gallery;
mod gameinfo;
mod mp4read;
mod mux;
mod phone;
mod ring;
mod settings;
mod ui;
mod util;
mod video;
mod viewer;
mod welcome;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, K32EmptyWorkingSet, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Controls::{InitCommonControlsEx, ICC_HOTKEY_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    GetKeyNameTextW, MapVirtualKeyW, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MAPVK_VK_TO_VSC, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONUSERCLICK, NIN_SELECT, NOTIFYICONDATAW,
    NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::Config;
use crate::devices::Target;
use crate::ring::{Packet, Shared};
use crate::util::{now_100ns, wide};

pub const WM_APP_TRAY: u32 = WM_APP + 1;
pub const WM_APP_SAVED: u32 = WM_APP + 2;
pub const WM_APP_APPLY: u32 = WM_APP + 3;
pub const WM_APP_SAVE: u32 = WM_APP + 4;
pub const WM_APP_SETTINGS: u32 = WM_APP + 5;
pub const WM_APP_HOOKKEY: u32 = WM_APP + 6;
pub const WM_APP_CLIPS: u32 = WM_APP + 7;
/// The settings window switched look; lParam = Box<String> ("midnight"/"arcade").
pub const WM_APP_THEME: u32 = WM_APP + 8;

// Keyboard-hook fallback state (read inside the hook callback).
static HOOK_VK: AtomicU32 = AtomicU32::new(0);
static HOOK_MODS: AtomicU32 = AtomicU32::new(0);
static HOOK_HWND: AtomicIsize = AtomicIsize::new(0);
static HOOK_PAUSED: AtomicBool = AtomicBool::new(false);

/// Low-level keyboard hook: only compares the key with the save hotkey and
/// posts a message. It never blocks or swallows keys.
unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && !HOOK_PAUSED.load(Ordering::Relaxed) && (wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN) {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if k.vkCode == HOOK_VK.load(Ordering::Relaxed) {
            let down = |vk: VIRTUAL_KEY| GetAsyncKeyState(vk.0 as i32) < 0;
            let mut m = 0u32;
            if down(VK_MENU) { m |= 1; }
            if down(VK_CONTROL) { m |= 2; }
            if down(VK_SHIFT) { m |= 4; }
            if down(VK_LWIN) || down(VK_RWIN) { m |= 8; }
            if m == HOOK_MODS.load(Ordering::Relaxed) {
                let h = HWND(HOOK_HWND.load(Ordering::Relaxed) as _);
                let _ = PostMessageW(Some(h), WM_APP_HOOKKEY, WPARAM(0), LPARAM(0));
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

const ID_SAVE: usize = 1001;
const ID_PAUSE: usize = 1002;
const ID_FOLDER: usize = 1003;
const ID_SETTINGS: usize = 1004;
const ID_EXIT: usize = 1005;
const ID_CLIPS: usize = 1006;

const TIMER_WATCH: usize = 1;
const TIMER_TRIM: usize = 2;
/// Window class / mutex name. LEANCLIP_INSTANCE=name runs a separate copy (for
/// testing next to the copy you're using); normally unset.
fn instance_name(base: &str) -> PCWSTR {
    static NAMES: std::sync::Mutex<Vec<Vec<u16>>> = std::sync::Mutex::new(Vec::new());
    let name = match std::env::var("LEANCLIP_INSTANCE") {
        Ok(i) if !i.is_empty() => format!("{base}_{i}"),
        _ => base.to_string(),
    };
    let w = wide(&name);
    let p = PCWSTR(w.as_ptr());
    NAMES.lock().unwrap().push(w); // keep the string alive for the whole run
    p
}

struct Pipeline {
    target: Target,
    stop: Arc<AtomicBool>,
    video: Option<JoinHandle<Result<(), String>>>,
    audio: Option<JoinHandle<Result<(), String>>>,
    buf: Shared,
    stats: Arc<video::Stats>,
}

struct App {
    hwnd: HWND,
    cfg: Config,
    pipe: Option<Pipeline>,
    paused: bool,
    icons: [HICON; 3],
    retry_at: i64,
    last_err: String,
    saving: bool,
    last_clip: Option<PathBuf>,
    taskbar_created: u32,
    last_stat_log: i64,
    hook: Option<HHOOK>,
    last_trigger: i64,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

// ---------------------------------------------------------------- helpers

pub fn hotkey_name(mods: u32, vk: u32) -> String {
    let mut s = String::new();
    if mods & 2 != 0 { s += "Ctrl+"; }
    if mods & 1 != 0 { s += "Alt+"; }
    if mods & 4 != 0 { s += "Shift+"; }
    if mods & 8 != 0 { s += "Win+"; }
    unsafe {
        let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
        let ext = matches!(vk, 0x21..=0x2E | 0x5B..=0x5D | 0x6F | 0x90);
        let lp = ((sc as i32) << 16) | if ext { 1 << 24 } else { 0 };
        let mut buf = [0u16; 64];
        let n = GetKeyNameTextW(lp, &mut buf);
        if n > 0 {
            s += &String::from_utf16_lossy(&buf[..n as usize]);
        } else {
            s += &format!("key {vk}");
        }
    }
    s
}

/// (private working set = RAM really used, commit charge) in bytes.
pub fn mem_usage() -> (usize, usize) {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
        (c.PrivateWorkingSetSize, c.PrivateUsage)
    }
}

fn copy_w(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn notify(hwnd: HWND, title: &str, text: &str, warn: bool) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_INFO;
    copy_w(&mut n.szInfoTitle, title);
    copy_w(&mut n.szInfo, text);
    n.dwInfoFlags = (if warn { NIIF_WARNING } else { NIIF_INFO }) | NIIF_NOSOUND;
    unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &n); }
}

unsafe fn make_icon(rgb: (u8, u8, u8), ring: bool) -> HICON {
    let sz = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()).max(16);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: sz,
            biHeight: -sz,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let hdc = GetDC(None);
    let Ok(color) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        ReleaseDC(None, hdc);
        return LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
    };
    ReleaseDC(None, hdc);
    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (sz * sz) as usize);
    let c = sz as f32 / 2.0;
    let r = sz as f32 * 0.44;
    for y in 0..sz {
        for x in 0..sz {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            let mut a = (r + 0.5 - d).clamp(0.0, 1.0);
            if ring {
                a *= (d - (r - sz as f32 * 0.16) + 0.5).clamp(0.0, 1.0);
            }
            // thin light rim so it reads on dark and light taskbars
            let rim = ((d - (r - 1.2)).clamp(0.0, 1.0)) * a * 0.8;
            let mix = |ch: u8| ((ch as f32 * (1.0 - rim) + 255.0 * rim) * a) as u32;
            let al = (a * 255.0) as u32;
            px[(y * sz + x) as usize] = (al << 24) | (mix(rgb.0) << 16) | (mix(rgb.1) << 8) | mix(rgb.2);
        }
    }
    let mask = CreateBitmap(sz, sz, 1, 1, None);
    let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let icon = CreateIconIndirect(&ii).unwrap_or_default();
    let _ = DeleteObject(mask.into());
    let _ = DeleteObject(color.into());
    icon
}

fn set_autostart(on: bool) {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    unsafe {
        if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let v = wide(&format!("\"{exe}\""));
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, key, w!("LeanClip"), REG_SZ.0, Some(v.as_ptr() as _), (v.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("LeanClip"));
        }
    }
}

pub fn open_path(target: &str, select: bool) {
    unsafe {
        if select {
            let args = wide(&format!("/select,\"{target}\""));
            ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL);
        } else {
            let _ = std::fs::create_dir_all(target);
            let t = wide(target);
            ShellExecuteW(None, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
        }
    }
}

// ---------------------------------------------------------------- pipeline

/// Which audio sources to open and which tracks to encode. Track 0 is the full
/// mix (desktop audio + mics, as before); then one track per chosen source.
fn audio_plan(cfg: &Config, target: &Target) -> (Vec<audio::SourceSpec>, Vec<audio::TrackSpec>, Option<audio::AutoApps>) {
    use audio::{AutoApps, Kind, SourceSpec, TrackSpec};
    // Every other program playing sound gets a track of its own (found while recording).
    // The game being recorded is left out: it has the Game track.
    let apps = cfg.track_apps.then(|| {
        let mut skip: Vec<String> = cfg.game_list().iter().map(|g| g.to_ascii_lowercase()).collect();
        if let Target::Window { exe, .. } = target {
            skip.push(exe.to_ascii_lowercase());
        }
        AutoApps { skip, volume: cfg.desktop_vol as f32 / 100.0 }
    });
    let mut specs: Vec<SourceSpec> = Vec::new();
    let mut mix = Vec::new();
    let mut own: Vec<(String, usize)> = Vec::new();
    let vol = |v: u32| v as f32 / 100.0;
    for (i, (id, v)) in [(&cfg.desktop_audio, cfg.desktop_vol), (&cfg.desktop_audio2, cfg.desktop2_vol)].into_iter().enumerate() {
        let real = |s: &String| if s == "default" { devices::default_audio_id(true).unwrap_or_default() } else { s.clone() };
        if id.is_empty() || (i == 1 && real(id) == real(&cfg.desktop_audio)) {
            continue;
        }
        mix.push(specs.len());
        let label = if i == 0 { "desktop audio".to_string() } else { "desktop audio 2".to_string() };
        specs.push(SourceSpec { kind: Kind::Device { id: id.clone(), loopback: true, exclude: cfg.exclude_list() }, volume: vol(v), label, denoise: 0.0 });
    }
    if cfg.track_game {
        if let Target::Window { hwnd, exe } = target {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(HWND(*hwnd as _), Some(&mut pid)) };
            if pid != 0 {
                own.push((gameinfo::display_name(exe, devices::pid_path(pid).as_deref()), specs.len()));
                specs.push(SourceSpec { kind: Kind::Process { exes: vec![], pid }, volume: vol(cfg.desktop_vol), label: format!("game audio ({exe})"), denoise: 0.0 });
            }
        }
    }
    let mics: Vec<(&String, u32)> = [(&cfg.mic1, cfg.mic1_vol), (&cfg.mic2, cfg.mic2_vol)].into_iter().filter(|(m, _)| !m.is_empty()).collect();
    let mics: Vec<(&String, u32)> = if mics.len() == 2 && mics[0].0 == mics[1].0 { mics[..1].to_vec() } else { mics };
    for (i, (id, v)) in mics.iter().enumerate() {
        mix.push(specs.len());
        if cfg.track_mic {
            own.push((if i == 0 { "Microphone".into() } else { "Microphone 2".into() }, specs.len()));
        }
        specs.push(SourceSpec { kind: Kind::Device { id: (*id).clone(), loopback: false, exclude: vec![] }, volume: vol(*v), label: format!("mic {}", i + 1), denoise: if cfg.noise_suppress { cfg.denoise_strength as f32 / 100.0 } else { 0.0 } });
    }
    if specs.is_empty() {
        return (specs, vec![], None);
    }
    if mix.is_empty() {
        mix = (0..specs.len()).collect();
    }
    let mut tracks = vec![TrackSpec { name: "All audio".into(), inputs: mix, always: true, bytes_per_sec: 24_000 }];
    for (name, i) in own {
        tracks.push(TrackSpec { name, inputs: vec![i], always: false, bytes_per_sec: 16_000 });
    }
    (specs, tracks, apps)
}

impl App {
    fn stop_pipeline(&mut self) {
        if let Some(mut p) = self.pipe.take() {
            p.stop.store(true, Ordering::Relaxed);
            if let Some(h) = p.video.take() {
                let _ = h.join();
            }
            if let Some(h) = p.audio.take() {
                let _ = h.join();
            }
            log!("pipeline stopped");
        }
    }

    fn start_pipeline(&mut self, target: Target) {
        self.stop_pipeline();
        if target == Target::Idle {
            self.update_tray();
            return;
        }
        let cfg = &self.cfg;
        let buf = ring::new_shared(cfg.seconds);
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(video::Stats::default());
        let vp = video::VideoParams { target: target.clone(), height: cfg.height, fps: cfg.fps, bitrate: cfg.mbps * 1_000_000, cursor: cfg.cursor, gpu: cfg.gpu, hevc: cfg.hevc };
        let (b, s, st) = (buf.clone(), stop.clone(), stats.clone());
        let video = std::thread::Builder::new().name("video".into()).spawn(move || video::run(vp, b, s, st)).ok();
        let (specs, tracks, apps) = audio_plan(cfg, &target);
        let audio = if specs.is_empty() {
            None
        } else {
            let (b, s) = (buf.clone(), stop.clone());
            std::thread::Builder::new().name("audio".into()).spawn(move || audio::run(specs, tracks, apps, b, s)).ok()
        };
        if let Target::Window { hwnd, exe } = &target {
            if let Some(path) = devices::exe_path(HWND(*hwnd as _)) {
                gameinfo::cache(&path, exe);
            }
        }
        log!("pipeline started: {:?}", target);
        self.pipe = Some(Pipeline { target, stop, video, audio, buf, stats });
        self.update_tray();
    }

    /// Every 2 s: notice crashed/finished capture, games opening/closing.
    fn watch(&mut self) {
        let now = now_100ns();
        let finished = self.pipe.as_ref().map(|p| p.video.as_ref().map(|h| h.is_finished()).unwrap_or(true)).unwrap_or(false);
        if finished {
            let mut p = self.pipe.take().unwrap();
            p.stop.store(true, Ordering::Relaxed);
            let r = p.video.take().map(|h| h.join());
            if let Some(h) = p.audio.take() {
                let _ = h.join();
            }
            match r {
                Some(Ok(Err(e))) => {
                    log!("video error: {e}");
                    if e != self.last_err {
                        notify(self.hwnd, "LeanClip can't record", &format!("{} - {}", p.target.short_name(), e), true);
                        self.last_err = e;
                    }
                    self.retry_at = now + 100_000_000;
                }
                Some(Err(_)) => {
                    log!("video thread panicked");
                    self.retry_at = now + 100_000_000;
                }
                _ => log!("video ended"),
            }
            self.update_tray();
        }
        if self.paused || now < self.retry_at {
            return;
        }
        let t = devices::resolve(&self.cfg);
        let cur = self.pipe.as_ref().map(|p| p.target.clone()).unwrap_or(Target::Idle);
        if t != cur {
            self.start_pipeline(t);
        }
        if let Some(p) = &self.pipe {
            if now - self.last_stat_log > 600_000_000 {
                self.last_stat_log = now;
                let b = p.buf.lock().unwrap();
                let (ws, pb) = mem_usage();
                log!(
                    "stats: arrived {} encoded {} dropped {} | buffer {} video pkts {:.1} MB, {} audio pkts | RAM private working set {:.1} MB, commit {:.1} MB",
                    p.stats.arrived.load(Ordering::Relaxed),
                    p.stats.encoded.load(Ordering::Relaxed),
                    p.stats.dropped.load(Ordering::Relaxed),
                    b.video.len(),
                    b.video_bytes as f64 / 1e6,
                    b.audio.len(),
                    ws as f64 / 1048576.0,
                    pb as f64 / 1048576.0
                );
            }
        }
    }

    fn status_text(&self) -> String {
        if self.paused {
            return "Paused".into();
        }
        match &self.pipe {
            None => {
                if self.cfg.only_games { "Waiting for a game".into() } else { "Not recording".into() }
            }
            Some(p) => {
                let res = if self.cfg.height == 0 { "native".to_string() } else { format!("{}p", self.cfg.height) };
                format!("Recording {} ({} {}fps, last {}s)", p.target.short_name(), res, self.cfg.fps, self.cfg.seconds)
            }
        }
    }

    fn update_tray(&self) {
        let mut n = nid(self.hwnd);
        n.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        n.hIcon = if self.paused { self.icons[1] } else if self.pipe.is_some() { self.icons[0] } else { self.icons[2] };
        let tip = format!("LeanClip - {}\n{} saves a clip", self.status_text(), hotkey_name(self.cfg.hk_mods, self.cfg.hk_vk));
        copy_w(&mut n.szTip, &tip);
        unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &n); }
    }

    fn add_tray(&self) {
        let mut n = nid(self.hwnd);
        n.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        n.uCallbackMessage = WM_APP_TRAY;
        n.hIcon = self.icons[2];
        copy_w(&mut n.szTip, "LeanClip");
        n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &n);
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &n);
        }
        self.update_tray();
    }

    fn register_hotkey(&mut self) {
        unsafe {
            HOOK_VK.store(self.cfg.hk_vk, Ordering::Relaxed);
            HOOK_MODS.store(self.cfg.hk_mods, Ordering::Relaxed);
            HOOK_HWND.store(self.hwnd.0 as isize, Ordering::Relaxed);
            // Fallback for games that block normal hotkeys (raw input with no hotkeys).
            if self.cfg.hook && self.hook.is_none() {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                match SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), Some(hinst.into()), 0) {
                    Ok(h) => self.hook = Some(h),
                    Err(e) => log!("keyboard hook failed: {e}"),
                }
            } else if !self.cfg.hook {
                if let Some(h) = self.hook.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
            let _ = UnregisterHotKey(Some(self.hwnd), 1);
            if RegisterHotKey(Some(self.hwnd), 1, HOT_KEY_MODIFIERS(self.cfg.hk_mods) | MOD_NOREPEAT, self.cfg.hk_vk).is_err() {
                let name = hotkey_name(self.cfg.hk_mods, self.cfg.hk_vk);
                log!("hotkey {name} unavailable (hook {})", self.hook.is_some());
                let text = if self.hook.is_some() {
                    format!("{name} is already used by another program. LeanClip still catches it with its keyboard hook, but that program will react too. Pick another key in Settings to avoid this.")
                } else {
                    format!("{name} is already used by another program. Pick another key in Settings.")
                };
                notify(self.hwnd, "Hotkey already in use", &text, true);
            }
        }
    }

    /// Hotkey and hook can both fire for one press; ignore repeats within 0.8 s.
    fn trigger_save(&mut self) {
        let now = now_100ns();
        if now - self.last_trigger < 8_000_000 {
            return;
        }
        self.last_trigger = now;
        self.save_clip();
    }

    fn save_clip(&mut self) {
        if self.saving {
            return;
        }
        let Some(p) = &self.pipe else {
            notify(self.hwnd, "Nothing to save", "LeanClip is not recording right now.", true);
            return;
        };
        let keep = self.cfg.seconds as i64 * 10_000_000;
        let (info, video, audio, names) = {
            let b = p.buf.lock().unwrap();
            let Some(info) = b.info.clone() else {
                drop(b);
                notify(self.hwnd, "Nothing to save yet", "Recording has only just started.", true);
                return;
            };
            let newest = b.video.back().map(|q| q.ts).unwrap_or(0);
            let cut = newest - keep;
            let start = b.video.iter().rposition(|q| q.key && q.ts <= cut).or_else(|| b.video.iter().position(|q| q.key)).unwrap_or(0);
            let v: Vec<Packet> = b.video.range(start..).cloned().collect();
            let t0 = v.first().map(|q| q.ts).unwrap_or(0);
            let a: Vec<Packet> = b.audio.iter().filter(|q| q.ts >= t0).cloned().collect();
            (info, v, a, b.audio_names.clone())
        };
        if video.is_empty() {
            notify(self.hwnd, "Nothing to save yet", "No frames captured yet.", true);
            return;
        }
        log!(
            "stats at save: arrived {} encoded {} dropped {}",
            p.stats.arrived.load(Ordering::Relaxed),
            p.stats.encoded.load(Ordering::Relaxed),
            p.stats.dropped.load(Ordering::Relaxed)
        );
        let st = unsafe { GetLocalTime() };
        let game: String = p.target.short_name().chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' }).collect();
        let name = format!("{} {:04}-{:02}-{:02} {:02}-{:02}-{:02}.mp4", game.trim(), st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond);
        let folder = PathBuf::from(&self.cfg.folder);
        let hwnd = self.hwnd.0 as isize;
        self.saving = true;
        std::thread::spawn(move || {
            let t = now_100ns();
            let path = folder.join(&name);
            let tmp = folder.join(format!("{name}.part"));
            let r = std::fs::create_dir_all(&folder)
                .and_then(|_| mux::write_mp4(&tmp, &info, &video, &audio, &names))
                .and_then(|_| std::fs::rename(&tmp, &path));
            let dur = video.last().map(|l| l.ts - video[0].ts).unwrap_or(0) as f64 / 1e7;
            let msg = match &r {
                Ok(()) => {
                    log!("saved {} ({:.1}s, {} frames, {} audio) in {} ms", path.display(), dur, video.len(), audio.len(), (now_100ns() - t) / 10_000);
                    (true, path.display().to_string())
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    log!("save failed: {e}");
                    (false, e.to_string())
                }
            };
            drop((video, audio));
            let b = Box::new(msg);
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_APP_SAVED, WPARAM(0), LPARAM(Box::into_raw(b) as isize));
            }
        });
    }

    fn phone_server(&self) {
        phone::stop();
        if self.cfg.phone && !phone::start(&self.cfg.folder, &self.cfg.phone_key) {
            notify(self.hwnd, "Phone viewer could not start", &format!("Port {} is in use by another program.", phone::PORT), true);
        }
    }

    fn apply(&mut self, new: Config) {
        ui::set_theme(&new.theme);
        let old = std::mem::replace(&mut self.cfg, new);
        self.cfg.save();
        if old.autostart != self.cfg.autostart {
            set_autostart(self.cfg.autostart);
        }
        if (old.phone, &old.folder, &old.phone_key) != (self.cfg.phone, &self.cfg.folder, &self.cfg.phone_key) {
            self.phone_server();
        }
        if old.hk_mods != self.cfg.hk_mods || old.hk_vk != self.cfg.hk_vk || old.hook != self.cfg.hook {
            self.register_hotkey();
        }
        let strip = |c: &Config| Config { hk_mods: 0, hk_vk: 0, hook: false, preset: String::new(), folder: String::new(), sound: false, autostart: false, theme: String::new(), target_view: 0, phone: false, phone_key: String::new(), ..c.clone() };
        if strip(&old) != strip(&self.cfg) {
            self.retry_at = 0;
            self.last_err.clear();
            self.stop_pipeline();
            if !self.paused {
                let t = devices::resolve(&self.cfg);
                self.start_pipeline(t);
            }
        }
        self.update_tray();
    }
}

// ---------------------------------------------------------------- window

fn show_menu(hwnd: HWND) {
    let Some((paused, hk, recording)) = with_app(|a| (a.paused, hotkey_name(a.cfg.hk_mods, a.cfg.hk_vk), a.pipe.is_some())) else { return };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let save = wide(&format!("Save clip\t{hk}"));
        let _ = AppendMenuW(m, if recording { MF_STRING } else { MF_STRING | MF_GRAYED }, ID_SAVE, PCWSTR(save.as_ptr()));
        let _ = AppendMenuW(m, MF_STRING, ID_PAUSE, if paused { w!("Resume recording") } else { w!("Pause recording") });
        let _ = AppendMenuW(m, MF_STRING, ID_CLIPS, w!("Your clips..."));
        let _ = AppendMenuW(m, MF_STRING, ID_FOLDER, w!("Open clips folder"));
        let _ = AppendMenuW(m, MF_STRING, ID_SETTINGS, w!("Settings..."));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, ID_EXIT, w!("Exit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        command(hwnd, cmd.0 as usize);
    }
}

/// While the settings window records a new hotkey, the old one must not fire.
pub fn set_hotkey_capture(on: bool) {
    HOOK_PAUSED.store(on, Ordering::Relaxed);
    with_app(|a| unsafe {
        if on {
            let _ = UnregisterHotKey(Some(a.hwnd), 1);
        } else {
            let _ = RegisterHotKey(Some(a.hwnd), 1, HOT_KEY_MODIFIERS(a.cfg.hk_mods) | MOD_NOREPEAT, a.cfg.hk_vk);
        }
    });
}

/// The app icon embedded by build.rs (resource id 1).
pub fn app_icon(size: i32) -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(Some(hinst.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

/// Put a LeanClip shortcut (with the app icon) on the desktop. COM must be initialised.
/// Save a LeanClip shortcut into a known folder (Desktop, Start menu Programs).
fn save_link(folder: &windows::core::GUID) -> windows::core::Result<PathBuf> {
    use windows::core::Interface;
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT};
    unsafe {
        let exe = std::env::current_exe().map_err(|_| windows::core::Error::from_thread())?;
        let dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
        let exe_w = wide(&exe.display().to_string());
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(exe_w.as_ptr()))?;
        link.SetWorkingDirectory(PCWSTR(wide(&dir).as_ptr()))?;
        link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0)?;
        link.SetDescription(w!("LeanClip - instant replay clipper"))?;
        let f = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None)?;
        let base = f.to_string().unwrap_or_default();
        CoTaskMemFree(Some(f.0 as _));
        let path = PathBuf::from(base).join("LeanClip.lnk");
        let pw = wide(&path.display().to_string());
        link.cast::<IPersistFile>()?.Save(PCWSTR(pw.as_ptr()), true)?;
        log!("shortcut created: {}", path.display());
        Ok(path)
    }
}

/// Desktop shortcut, plus a Start menu entry so Windows Search finds LeanClip.
pub fn create_shortcut() -> windows::core::Result<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};
    let _ = save_link(&FOLDERID_Programs);
    save_link(&FOLDERID_Desktop)
}

/// Make sure the Start menu entry exists (Windows Search only lists apps that have one).
fn ensure_start_menu() {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Programs, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // A test copy (LEANCLIP_INSTANCE) must not point the real Start menu at itself.
    if std::env::var("LEANCLIP_INSTANCE").map(|v| !v.is_empty()).unwrap_or(false) {
        return;
    }
    let base = unsafe {
        let Ok(f) = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None) else { return };
        let b = f.to_string().unwrap_or_default();
        CoTaskMemFree(Some(f.0 as _));
        b
    };
    if !base.is_empty() && !PathBuf::from(base).join("LeanClip.lnk").exists() {
        let _ = save_link(&FOLDERID_Programs);
    }
}

pub fn open_clips(hwnd: HWND) {
    if let Some(cfg) = with_app(|a| a.cfg.clone()) {
        gallery::open(hwnd, &cfg);
    }
}

/// Replay buffer size in MB while recording; None when not recording (or busy).
pub fn clip_buffer_mb() -> Option<f64> {
    with_app(|a| {
        let p = a.pipe.as_ref().filter(|_| !a.paused)?;
        let b = p.buf.lock().unwrap();
        Some((b.video_bytes + b.audio_bytes) as f64 / 1048576.0)
    })
    .flatten()
}

fn open_settings(hwnd: HWND) {
    let Some((cfg, status)) = with_app(|a| {
        let (ws, _) = mem_usage();
        let now = match (&a.pipe, a.paused) {
            (Some(p), false) => format!("Recording {}", p.target.short_name()),
            _ => a.status_text(),
        };
        (a.cfg.clone(), (now, ws as f64 / 1048576.0))
    }) else { return };
    settings::open(hwnd, &cfg, &status.0, status.1);
}

fn command(hwnd: HWND, id: usize) {
    match id {
        ID_SAVE => {
            with_app(|a| a.save_clip());
        }
        ID_PAUSE => {
            with_app(|a| {
                a.paused = !a.paused;
                if a.paused {
                    a.stop_pipeline();
                } else {
                    a.retry_at = 0;
                    a.watch();
                }
                a.update_tray();
            });
        }
        ID_FOLDER => {
            if let Some(f) = with_app(|a| a.cfg.folder.clone()) {
                open_path(&f, false);
            }
        }
        ID_SETTINGS => open_settings(hwnd),
        ID_CLIPS => open_clips(hwnd),
        ID_EXIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_TRAY => {
            let ev = (lp.0 & 0xffff) as u32;
            match ev {
                WM_CONTEXTMENU | WM_RBUTTONUP => show_menu(hwnd),
                NIN_SELECT | WM_LBUTTONDBLCLK => open_settings(hwnd),
                NIN_BALLOONUSERCLICK => {
                    // "Clip saved" -> show it in the clips window; other notices -> settings.
                    if with_app(|a| a.last_clip.is_some()).unwrap_or(false) {
                        open_clips(hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY | WM_APP_SAVE | WM_APP_HOOKKEY => {
            with_app(|a| a.trigger_save());
            LRESULT(0)
        }
        WM_APP_SETTINGS => {
            open_settings(hwnd);
            LRESULT(0)
        }
        WM_APP_CLIPS => {
            open_clips(hwnd);
            LRESULT(0)
        }
        WM_APP_SAVED => {
            let b: Box<(bool, String)> = Box::from_raw(lp.0 as *mut (bool, String));
            with_app(|a| {
                a.saving = false;
                if b.0 {
                    a.last_clip = Some(PathBuf::from(&b.1));
                    if a.cfg.sound {
                        let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_OK);
                    }
                    let file = b.1.rsplit('\\').next().unwrap_or(&b.1).to_string();
                    notify(a.hwnd, "Clip saved", &format!("{file}\nClick to see your clips."), false);
                } else {
                    notify(a.hwnd, "Saving the clip failed", &b.1, true);
                }
            });
            gallery::refresh();
            LRESULT(0)
        }
        WM_APP_THEME => {
            let t: Box<String> = Box::from_raw(lp.0 as *mut String);
            ui::set_theme(&t);
            with_app(|a| {
                a.cfg.theme = *t;
                a.cfg.save();
            });
            LRESULT(0)
        }
        WM_APP_APPLY => {
            let c: Box<Config> = Box::from_raw(lp.0 as *mut Config);
            with_app(|a| a.apply(*c));
            SetTimer(Some(hwnd), TIMER_TRIM, 3000, None);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_WATCH {
                with_app(|a| a.watch());
            } else if wp.0 == TIMER_TRIM {
                let _ = KillTimer(Some(hwnd), TIMER_TRIM);
                if settings::hwnd().is_none() && gallery::hwnd().is_none() {
                    let _ = K32EmptyWorkingSet(GetCurrentProcess());
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|a| {
                a.stop_pipeline();
                if let Some(h) = a.hook.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid(a.hwnd));
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            if let Some(tc) = with_app(|a| a.taskbar_created) {
                if msg == tc && tc != 0 {
                    with_app(|a| a.add_tray());
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        // `LeanClip.exe --save` / `--settings` talk to the running copy.
        let class = instance_name("LeanClipTray");
        let existing = FindWindowW(class, None).ok();
        if args.first().map(|a| a == "--create-shortcut").unwrap_or(false) {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = create_shortcut();
            return;
        }
        // `LeanClip.exe --view <clip.mp4>`: just the clip viewer, in this process.
        if args.first().map(|a| a == "--view").unwrap_or(false) {
            if let Some(file) = args.get(1) {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                ui::set_theme(&Config::load().theme);
                viewer::open(HWND::default(), std::path::Path::new(file));
                let mut m = MSG::default();
                while GetMessageW(&mut m, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            return;
        }
        if let Some(a) = args.first() {
            let m = match a.as_str() {
                "--save" => Some(WM_APP_SAVE),
                "--settings" => Some(WM_APP_SETTINGS),
                "--clips" => Some(WM_APP_CLIPS),
                "--exit" => Some(WM_CLOSE),
                _ => None,
            };
            if let (Some(m), Some(h)) = (m, existing) {
                let _ = PostMessageW(Some(h), m, WPARAM(0), LPARAM(0));
                return;
            }
        }
        let _mutex = CreateMutexW(None, true, instance_name("Local\\LeanClipSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Some(h) = existing {
                let _ = PostMessageW(Some(h), WM_APP_SETTINGS, WPARAM(0), LPARAM(0));
            }
            return;
        }

        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        ensure_start_menu();
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_HOTKEY_CLASS | ICC_STANDARD_CLASSES };
        let _ = InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, hIcon: app_icon(32), ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("LeanClip"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(hinst.into()), None) else {
            return;
        };
        // The first ShowWindow in a process obeys the launcher's show state (often
        // "minimized" from shortcuts/scripts); spend it on the hidden tray window.
        let _ = ShowWindow(hwnd, SW_HIDE);

        let first_run = !util::app_dir().join("settings.ini").exists();
        let mut cfg = Config::load();
        ui::set_theme(&cfg.theme);
        if first_run {
            // First start: let the user pick where clips go (cancel keeps Videos\LeanClip).
            cfg.folder = welcome::ask_folder(&cfg.folder);
            cfg.save();
        }
        log!("LeanClip {} starting", env!("CARGO_PKG_VERSION"));
        let app = App {
            hwnd,
            cfg,
            pipe: None,
            paused: false,
            icons: [make_icon((228, 38, 38), false), make_icon((140, 140, 140), false), make_icon((228, 38, 38), true)],
            retry_at: 0,
            last_err: String::new(),
            saving: false,
            last_clip: None,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            last_stat_log: now_100ns(),
            hook: None,
            last_trigger: 0,
        };
        APP.with(|a| *a.borrow_mut() = Some(app));
        with_app(|a| {
            a.add_tray();
            a.register_hotkey();
            a.phone_server();
            a.watch();
            if first_run {
                notify(a.hwnd, "LeanClip is running", &format!("{} saves the last {} seconds. Right-click the tray icon for settings.", hotkey_name(a.cfg.hk_mods, a.cfg.hk_vk), a.cfg.seconds), false);
            }
        });
        SetTimer(Some(hwnd), TIMER_WATCH, 2000, None);
        SetTimer(Some(hwnd), TIMER_TRIM, 8000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if let Some(sw) = settings::hwnd() {
                if IsDialogMessageW(sw, &msg).as_bool() {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log!("exit");
    }
}
