//! Settings window, dark teal style. Everything (window, fonts, the paint
//! buffer) is created when it opens and freed when it closes, so it costs
//! nothing while you play.
//!
//! Drawing: one off-screen 32-bit buffer holds the background (navy + teal
//! glow), cards, field boxes and all text. Shapes are anti-aliased with a
//! small signed-distance rasteriser; text is GDI ClearType. Buttons, toggles
//! and the hotkey box are owner-drawn on top of a copy of that buffer.

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW, CDDS_PREPAINT, CDDS_ITEMPREPAINT, CDRF_NOTIFYITEMDRAW, CDRF_DODEFAULT, CDRF_SKIPDEFAULT, TBCD_CHANNEL, TBCD_THUMB, InitCommonControlsEx, INITCOMMONCONTROLSEX, ICC_BAR_CLASSES, SetWindowTheme, DRAWITEMSTRUCT, ODS_COMBOBOXEDIT, ODS_FOCUS, ODS_SELECTED, ODT_COMBOBOX};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_TAB};
use windows::Win32::UI::Shell::{ShellExecuteW, FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::Config;
use crate::devices;
use crate::ui::*;
use crate::util::{from_wide, wide};

const ID_TARGET: i32 = 101;
const ID_REFRESH: i32 = 102;
const ID_ONLYGAMES: i32 = 103;
const ID_GAMES: i32 = 104;
const ID_RES: i32 = 105;
const ID_FPS: i32 = 106;
const ID_MBPS: i32 = 107;
const ID_SECS: i32 = 108;
const ID_DESK: i32 = 109;
const ID_DESKVOL: i32 = 110;
const ID_MIC1: i32 = 111;
const ID_MIC1VOL: i32 = 112;
const ID_MIC2: i32 = 113;
const ID_MIC2VOL: i32 = 114;
const ID_HOTKEY: i32 = 115;
const ID_FOLDER: i32 = 116;
const ID_BROWSE: i32 = 117;
const ID_CURSOR: i32 = 118;
const ID_SOUND: i32 = 119;
const ID_AUTOSTART: i32 = 120;
const ID_PRESET: i32 = 122;
const ID_ENCODER: i32 = 123;
const ID_CODEC: i32 = 125;
const ID_LENGTH: i32 = 127;
const ID_HOOK: i32 = 128;
const ID_SHORTCUT: i32 = 129;
const ID_CLIPS: i32 = 130;
const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_TRACK_GAME: i32 = 131;
const ID_TRACK_APPS: i32 = 132;
const ID_TRACK_MIC: i32 = 134;
const ID_NO_SPOTIFY: i32 = 135;
const ID_DENOISE: i32 = 136;
const ID_HIDDEN: i32 = 137;
const ID_VIEW: i32 = 138;
const ID_DESK2: i32 = 139;
const ID_DESK2VOL: i32 = 140;
const ID_DENOISE_LVL: i32 = 141;
const ID_THEME: i32 = 142;
/// Posted to itself when a new look is picked.
const WM_SWITCH_LOOK: u32 = WM_USER + 100;
/// From the update check: lParam = Box<String> with the newer version's tag.
const WM_UPDATE: u32 = WM_USER + 101;
const RELEASES: &str = "https://github.com/Tomski889/LeanClip/releases/latest";
/// Midnight's side menu: Recording, Audio, Hotkey & saving.
const NAVS: [i32; 4] = [150, 151, 152, 153];
const TBM_GETPOS: u32 = WM_USER;
const TBM_SETPOS: u32 = WM_USER + 5;
const TBM_SETRANGE: u32 = WM_USER + 6;
/// Record list looks: (label, config value).
const VIEWS: [&str; 3] = ["Name + icon", "Name only", "Icon only"];
const TOGGLES: [i32; 11] = [ID_ONLYGAMES, ID_HOOK, ID_CURSOR, ID_SOUND, ID_AUTOSTART, ID_TRACK_GAME, ID_TRACK_APPS, ID_TRACK_MIC, ID_NO_SPOTIFY, ID_DENOISE, ID_PHONE];

/// (config key, label, height, fps, Mbit/s)
const PRESETS: [(&str, &str, u32, u32, u32); 3] = [
    ("low", "Low Quality - 360p 24 FPS", 360, 24, 3),
    ("standard", "Standard - 720p 60 FPS", 720, 60, 7),
    ("high", "High Quality - 1080p 60 FPS", 1080, 60, 15),
];
const RES: [(u32, &str); 7] = [
    (360, "Low (360p)"),
    (480, "Medium (480p)"),
    (720, "High (720p)"),
    (1080, "Full HD (1080p)"),
    (1440, "QHD 2K (1440p)"),
    (2160, "UHD 4K (2160p)"),
    (0, "Native (source size)"),
];
const FPS: [u32; 5] = [24, 30, 60, 120, 144];
const MBPS: [u32; 11] = [3, 5, 7, 10, 15, 20, 25, 30, 50, 70, 100];
const LENGTHS: [(u32, &str); 5] = [(15, "15 seconds"), (30, "30 seconds"), (60, "1 minute"), (120, "2 minutes"), (300, "5 minutes")];

// ------------------------------------------------------------------ state

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Muted,
    Small,
    Text,
    AccentRight,
    TextRight,
    SmallCenter,
}

/// How a control is drawn, besides the plain look of its kind.
#[derive(Clone, PartialEq)]
enum Sty {
    /// Toggle: text on the left, switch on the right.
    SwitchRight,
    /// Toggle: text on the left, the "on" or "off" word on the right, line under it.
    OnOff(&'static str, &'static str),
    /// Toggle: a pill chip.
    Chip,
    /// Combo: label on the left, value and an arrow on the right, line under it.
    Row(String),
    /// Combo: glyph, bold label and the chosen device under it.
    Source(String, char),
    /// Combo: plain box with a short form of the value (1440p).
    Short,
    /// Button choosing item `.1` of combo `.0` (one part of a segmented control).
    Seg(i32, usize),
    /// Button showing item `.1` of combo `.0` as a card.
    Pick(i32, usize),
    /// Button: text on the left, arrow on the right, line under it.
    RowButton,
    /// Button: volume of source `.0` with an arrow; opens the 25-200% presets.
    VolMenu(usize),
}

/// Volume presets offered by the % buttons.
const VOL_PRESETS: [u32; 5] = [25, 50, 100, 150, 200];

/// Page tag for controls that keep a value but are never shown.
const HIDE: u8 = 254;
/// Volume sliders and the hidden % boxes they fill: (slider id, edit id).
const VOLS: [(i32, i32); 4] = [(160, ID_DESKVOL), (161, ID_DESK2VOL), (162, ID_MIC1VOL), (163, ID_MIC2VOL)];
const ID_CHANGEKEY: i32 = 143;
const ID_PHONE: i32 = 144;
/// Segoe MDL2 Assets glyphs.
const G_REC: char = '\u{E7C8}';
const G_VOL: char = '\u{E767}';
const G_KEYS: char = '\u{E765}';
const G_GRID: char = '\u{E8A9}';
const G_MIC: char = '\u{E1D6}';
const G_STAR: char = '\u{E734}';
const G_SCREEN: char = '\u{E7F4}';
const G_DOWN: &str = "\u{E70D}";
const G_RIGHT: &str = "\u{E76C}";

fn sty_of(st: &State, id: i32) -> Option<Sty> {
    st.styles.iter().find(|s| s.0 == id).map(|s| s.1.clone())
}

fn is_vertical(h: HWND) -> bool {
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) & 2 != 0 }
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// Splits a Record list label into a card title, a line under it, and a glyph.
fn split_target(text: &str) -> (String, String, Option<char>) {
    if text.starts_with("Auto") {
        return ("Auto".into(), "Open game, else monitor".into(), Some(G_STAR));
    }
    if let Some((name, rest)) = text.split_once("  (") {
        return (name.into(), rest.trim_end_matches(')').into(), None);
    }
    if text.starts_with("Monitor") || text.contains(" - ") {
        let (a, b) = text.split_once(" - ").unwrap_or((text, ""));
        let (name, extra) = a.split_once(" (").unwrap_or((a, ""));
        let sub = [extra.trim_end_matches(')'), b].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00B7} ");
        return (name.into(), sub, Some(G_SCREEN));
    }
    (text.into(), String::new(), None)
}

fn initials(t: &str) -> String {
    let w: Vec<char> = t.split_whitespace().filter_map(|w| w.chars().next()).filter(|c| c.is_alphanumeric()).collect();
    match w.len() {
        0 => "?".into(),
        1 => t.chars().filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase(),
        _ => w.iter().take(2).collect::<String>().to_uppercase(),
    }
}

/// Track names of the newest clip, as the clip viewer shows them (not All audio).
fn last_clip_tracks(folder: &str) -> Vec<String> {
    let newest = std::fs::read_dir(folder)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.flatten())
        .filter(|e| e.path().extension().map(|x| x.eq_ignore_ascii_case("mp4")).unwrap_or(false))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|x| x.0);
    let Some((_, path)) = newest else { return vec![] };
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let game = crate::gameinfo::key(&crate::gallery::split_name(&stem).0);
    crate::mp4read::read(&path)
        .map(|t| t.into_iter().filter(|t| !t.is_video && t.name != "All audio").map(|t| crate::viewer::nice(&t.name, &game)).collect())
        .unwrap_or_default()
}

/// Page tag for things shown on every page (Midnight) or the only page (Arcade).
const ALL: u8 = 255;
/// Midnight's pages: (title, line under it).
const PAGES: [(&str, &str); 3] = [
    ("Recording", "What LeanClip watches, and how good the replay looks."),
    ("Audio", "Where the sound comes from, and which tracks each clip gets."),
    ("Hotkey & saving", "How you save a clip, and where it goes."),
];

fn theme_of(cfg: &Config) -> Theme {
    THEMES.into_iter().find(|t| t.name == cfg.theme).unwrap_or(MIDNIGHT)
}

struct Label {
    r: RECT,
    text: String,
    kind: Kind,
    page: u8,
}

struct Fonts {
    body: HFONT,
    bold: HFONT,
    title: HFONT,
    small: HFONT,
    brand: HFONT,
    mono: HFONT,
    small_bold: HFONT,
    /// Segoe MDL2 Assets, for glyphs.
    icon: HFONT,
    icon_small: HFONT,
    /// Arcade's big seconds number.
    big: HFONT,
    /// Arcade's keycaps.
    cap: HFONT,
}

struct State {
    /// A newer release was found: the note says so and opens the download page.
    update: bool,
    /// Volume of each source as shown on its % button.
    vol_text: [String; 4],
    hwnd: HWND,
    tray: HWND,
    k: f32,
    th: Theme,
    /// Midnight page shown now (0-2).
    page: u8,
    /// Every child control with its page, to show/hide on a page switch.
    ctls: Vec<(HWND, u8)>,
    /// Kept to reopen the window in the other look.
    status: String,
    ram: f64,
    /// RAM this window itself added, found on the first RAM tick (None until then).
    win_mb: Option<f64>,
    fonts: Fonts,
    field_brush: HBRUSH,
    /// Background of the strength slider (it sits on a card).
    card_brush: HBRUSH,
    /// Record list look (index into VIEWS).
    view: u32,
    /// Each slider's "80%" label (index into `labels`) and hidden % box (0 = none).
    vals: Vec<(i32, usize, i32)>,
    /// How a control is drawn (see Sty).
    styles: Vec<(i32, Sty)>,
    panels: Vec<(RECT, u8)>,
    lines: Vec<(RECT, u8)>,
    /// Arcade's replay buffer bar, and how many of its 5 parts are lit.
    meter: Option<RECT>,
    meter_n: usize,
    /// Background of the noise slider when it sits on a panel.
    panel_brush: HBRUSH,
    canvas: Option<Canvas>,
    icon: HICON,
    cards: Vec<(RECT, String, u8)>,
    fields: Vec<(RECT, u8)>,
    labels: Vec<Label>,
    warn_rect: (RECT, u8),
    est_rect: (RECT, u8),
    gpu_rect: (RECT, u8),
    note_rect: (RECT, u8),
    warn: String,
    est: String,
    gpu: String,
    note: (String, bool),
    chips: Vec<String>,
    hk_vk: u32,
    hk_mods: u32,
    capturing: bool,
    targets: Vec<String>,
    /// Logos for the Record list, one per item (null = none). Destroyed on refill/close.
    target_icons: Vec<HICON>,
    res: Vec<u32>,
    fps: Vec<u32>,
    mbps: Vec<u32>,
    desk: Vec<String>,
    mic: Vec<String>,
    base: Config,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub fn hwnd() -> Option<HWND> {
    ST.with(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.hwnd)))
}

fn with_st<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

unsafe fn item(h: HWND, id: i32) -> HWND {
    GetDlgItem(Some(h), id).unwrap_or_default()
}

unsafe fn send(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    SendMessageW(h, msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0
}

unsafe fn get_text(h: HWND) -> String {
    let n = GetWindowTextLengthW(h);
    let mut b = vec![0u16; n as usize + 1];
    GetWindowTextW(h, &mut b);
    from_wide(&b)
}

unsafe fn set_text(h: HWND, s: &str) {
    let w = wide(s);
    let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
}

unsafe fn combo_fill(h: HWND, labels: &[String], sel: usize) {
    send(h, CB_RESETCONTENT, 0, 0);
    for l in labels {
        let w = wide(l);
        send(h, CB_ADDSTRING, 0, w.as_ptr() as isize);
    }
    send(h, CB_SETCURSEL, sel, 0);
}

unsafe fn combo_sel(h: HWND) -> usize {
    send(h, CB_GETCURSEL, 0, 0).max(0) as usize
}

unsafe fn toggled(h: HWND, id: i32) -> bool {
    GetWindowLongPtrW(item(h, id), GWLP_USERDATA) != 0
}

// ------------------------------------------------------------------ lists

/// The Record list: Auto, monitors, then every open program with a window (games
/// first), each with its logo key. Logos and names are cached to disk here.
fn target_list(cfg: &Config) -> (Vec<String>, Vec<String>, Vec<String>, usize) {
    let mut labels = vec!["Auto (open game, else main monitor)".to_string()];
    let mut vals = vec!["auto".to_string()];
    let mut icons = vec![String::new()];
    for m in devices::monitors() {
        labels.push(devices::monitor_label(&m));
        vals.push(format!("monitor:{}", m.device));
        icons.push(String::new());
    }
    let mut seen = std::collections::HashSet::new();
    // windows() lists games first.
    for wd in devices::windows(cfg).into_iter().filter(|w| w.is_game || !cfg.hidden_list().contains(&w.exe.to_ascii_lowercase())) {
        if !seen.insert(wd.exe.to_ascii_lowercase()) {
            continue;
        }
        crate::gameinfo::cache(&wd.path, &wd.exe);
        let name = crate::gameinfo::name(&wd.exe).unwrap_or_else(|| wd.exe.trim_end_matches(".exe").to_string());
        labels.push(format!("{name}  ({})", wd.exe));
        vals.push(format!("window:{}", wd.exe));
        icons.push(crate::gameinfo::key(&wd.exe));
    }
    let mut sel = vals.iter().position(|v| v.eq_ignore_ascii_case(&cfg.target));
    if sel.is_none() {
        if let Some(exe) = cfg.target.strip_prefix("window:") {
            let name = crate::gameinfo::name(exe).unwrap_or_else(|| exe.to_string());
            labels.push(format!("{name} (not running now)"));
            vals.push(cfg.target.clone());
            icons.push(crate::gameinfo::key(exe));
            sel = Some(vals.len() - 1);
        } else if let Some(dev) = cfg.target.strip_prefix("monitor:") {
            labels.push(format!("{dev} (not connected)"));
            vals.push(cfg.target.clone());
            icons.push(String::new());
            sel = Some(vals.len() - 1);
        }
    }
    (labels, vals, icons, sel.unwrap_or(0))
}

fn audio_list(render: bool, current: &[&str]) -> (Vec<String>, Vec<String>) {
    let mut labels = vec!["None".to_string(), if render { "Default output device" } else { "Default microphone" }.to_string()];
    let mut vals = vec![String::new(), "default".to_string()];
    for d in devices::audio_devices(render) {
        labels.push(d.name);
        vals.push(d.id);
    }
    for c in current {
        if !vals.iter().any(|v| v == c) {
            labels.push("(device not connected)".into());
            vals.push(c.to_string());
        }
    }
    (labels, vals)
}

unsafe fn quality(h: HWND) -> (u32, u32, u32) {
    let (ri, fi, mi) = (combo_sel(item(h, ID_RES)), combo_sel(item(h, ID_FPS)), combo_sel(item(h, ID_MBPS)));
    with_st(|s| {
        (
            s.res.get(ri).copied().unwrap_or(1080),
            s.fps.get(fi).copied().unwrap_or(60),
            s.mbps.get(mi).copied().unwrap_or(15),
        )
    })
    .unwrap_or((1080, 60, 15))
}

unsafe fn select_value(h: HWND, id: i32, vals: &[u32], v: u32) {
    if let Some(i) = vals.iter().position(|&x| x == v) {
        send(item(h, id), CB_SETCURSEL, i, 0);
    }
}

fn preset_index(height: u32, fps: u32, mbps: u32) -> usize {
    PRESETS.iter().position(|p| p.2 == height && p.3 == fps && p.4 == mbps).unwrap_or(PRESETS.len())
}

fn gpu_label() -> String {
    match devices::gpu_name() {
        Some((name, _)) => name,
        None => "Hardware encoder".into(),
    }
}

fn mods_prefix(m: u32) -> String {
    let mut s = String::new();
    if m & 2 != 0 { s += "Ctrl+"; }
    if m & 1 != 0 { s += "Alt+"; }
    if m & 4 != 0 { s += "Shift+"; }
    if m & 8 != 0 { s += "Win+"; }
    s
}

// ------------------------------------------------------------------ drawing

/// Daylight's RAM pill: "App RAM 42.1 MB · Clipping RAM 37.3 MB (buffer 9.1 MB)".
fn ram_pill(chips: &[String]) -> String {
    format!("{}  \u{00B7}  {}", chips.get(3).map(|c| c.as_str()).unwrap_or(""), clip_line(chips))
}

/// Repaint the whole background buffer: glow, header, chips, cards, labels.
unsafe fn render(st: &mut State) {
    let k = st.k;
    let s = |v: f32| v * k;
    let si = |v: f32| v.round() as i32;
    let th = st.th;
    let pg = st.page;
    let vis = |p: u8| p == ALL || p == pg;
    let Some(cv) = st.canvas.as_mut() else { return };
    let _ = GdiFlush();
    let w = cv.w;
    let (wf, hf) = (cv.w as f32, cv.h as f32);
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    paint_bg(cv, &th);
    let mut chip = (0.0f32, 0.0f32);
    let rec_text = st.chips.first().cloned().unwrap_or_default().to_uppercase();
    let mut pills = (0.0f32, 0.0f32, 0.0f32);
    if th.tabs {
        // White header + tab bar, white footer bar, status and RAM pills on the right.
        cv.rr(0.0, 0.0, wf, s(116.0), 0.0, Fill::Solid(th.side), None);
        cv.rr(0.0, s(72.0), wf, 1.0, 0.0, Fill::Solid(th.card_edge), None);
        cv.rr(0.0, s(116.0) - 1.0, wf, 1.0, 0.0, Fill::Solid(th.card_edge), None);
        cv.rr(0.0, hf - s(84.0), wf, s(84.0), 0.0, Fill::Solid(th.side), None);
        cv.rr(0.0, hf - s(84.0), wf, 1.0, 0.0, Fill::Solid(th.card_edge), None);
        cv.rr(s(28.0), s(18.0), s(36.0), s(36.0), s(18.0), Fill::Solid(th.text), None);
        let ram_w = cv.text_width(st.fonts.small, &ram_pill(&st.chips)) as f32 + s(24.0);
        let st_w = cv.text_width(st.fonts.small, st.chips.first().map(|c| c.as_str()).unwrap_or("")) as f32 + s(37.0);
        let ram_x = wf - s(28.0) - ram_w;
        let st_x = ram_x - s(8.0) - st_w;
        pills = (st_x, st_w, ram_w);
        cv.rr(st_x, s(22.0), st_w, s(28.0), s(14.0), Fill::Solid((236, 253, 245)), None);
        cv.rr(st_x + s(12.0), s(32.5), s(7.0), s(7.0), s(3.5), Fill::Solid(th.rec), None);
        cv.rr(ram_x, s(22.0), ram_w, s(28.0), s(14.0), Fill::Solid((243, 244, 246)), None);
    } else if th.sidebar {
        cv.rr(0.0, 0.0, s(224.0), hf, 0.0, Fill::Solid(th.side), None);
        cv.rr(s(224.0) - 1.0, 0.0, 1.0, hf, 0.0, Fill::Solid(th.card_edge), None);
        cv.rr(s(24.0), s(24.0), s(38.0), s(38.0), s(11.0), Fill::HGrad(th.accent, th.accent2), None);
        cv.rr(s(16.0), hf - s(176.0), s(192.0), s(160.0), s(12.0), Fill::Solid(th.card), Some(th.card_edge));
        cv.rr(s(30.0), hf - s(158.0), s(9.0), s(9.0), s(4.5), Fill::Solid(th.rec), None);
    } else if !th.arcade() {
        cv.rr(s(22.0), s(18.0), s(38.0), s(38.0), s(11.0), Fill::HGrad(th.accent, th.accent2), None);
    } else {
        // "LEANCLIP" then a REC chip with the status.
        let bw = (cv.text_width(st.fonts.brand, "LEAN") + cv.text_width(st.fonts.brand, "CLIP")) as f32;
        let cw = cv.text_width(st.fonts.mono, &rec_text) as f32 + s(34.0);
        chip = (s(22.0) + bw + s(16.0), cw);
        cv.rr(chip.0, s(24.0), cw, s(26.0), s(4.0), Fill::Solid(th.sel), None);
        cv.rr(chip.0 + s(10.0), s(33.0), s(8.0), s(8.0), s(4.0), Fill::Solid(th.rec), None);
    }
    for (r, _, p) in &st.cards {
        if vis(*p) {
            cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, s(th.radius), Fill::Solid(th.card), Some(th.card_edge));
        }
    }
    for (r, p) in &st.fields {
        if vis(*p) {
            cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, s(th.small_radius * 0.8), Fill::Solid(th.field), Some(th.field_edge));
        }
    }
    for (r, p) in &st.panels {
        if vis(*p) {
            cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, s(th.small_radius), Fill::Solid(th.raised), None);
        }
    }
    for (r, p) in &st.lines {
        if vis(*p) {
            cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, 1.0, 0.0, Fill::Solid(th.card_edge), None);
        }
    }
    let wr = st.warn_rect.0;
    if vis(st.warn_rect.1) && !st.warn.is_empty() {
        cv.rr(wr.left as f32, wr.top as f32, (wr.right - wr.left) as f32, (wr.bottom - wr.top) as f32, s(th.small_radius), Fill::Solid(th.warn_bg), None);
    }
    if let Some(m) = st.meter {
        let n = 5;
        let gap = s(4.0);
        let sw = ((m.right - m.left) as f32 - gap * (n - 1) as f32) / n as f32;
        for i in 0..n {
            let lit = i < st.meter_n;
            let col = if lit { mix(mix(th.bg, th.accent, 0.4), th.accent, i as f32 / (n - 1) as f32) } else { th.off };
            cv.rr(m.left as f32 + i as f32 * (sw + gap), m.top as f32, sw, (m.bottom - m.top) as f32, s(2.0), Fill::Solid(col), None);
        }
    }
    // GDI text after all pixel work.
    let one = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
    if th.tabs {
        let get = |i: usize| st.chips.get(i).map(|c| c.as_str()).unwrap_or("");
        cv.text(st.fonts.small, (255, 255, 255), RECT { left: si(s(28.0)), top: si(s(18.0)), right: si(s(64.0)), bottom: si(s(54.0)) }, "\u{25B6}", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        cv.text(st.fonts.brand, th.text, RECT { left: si(s(76.0)), top: si(s(14.0)), right: si(pills.0), bottom: si(s(40.0)) }, "LeanClip", DT_SINGLELINE);
        // "Press Alt+F10 to save the last 30 seconds", the key in bold.
        let sub = RECT { left: si(s(76.0)), top: si(s(40.0)), right: si(pills.0), bottom: si(s(58.0)) };
        let p1 = "Press ";
        let x1 = sub.left + cv.text_width(st.fonts.small, p1);
        let x2 = x1 + cv.text_width(st.fonts.small_bold, get(4)) + si(s(4.0));
        cv.text(st.fonts.small, th.muted, sub, p1, one);
        cv.text(st.fonts.small_bold, th.text, RECT { left: x1, ..sub }, get(4), one);
        cv.text(st.fonts.small, th.muted, RECT { left: x2, ..sub }, &format!("to save the last {} seconds", get(5)), one);
        cv.text(st.fonts.small, (4, 120, 87), RECT { left: si(pills.0 + s(25.0)), top: si(s(22.0)), right: si(pills.0 + pills.1), bottom: si(s(50.0)) }, get(0), one);
        let ram_x = pills.0 + pills.1 + s(8.0);
        cv.text(st.fonts.small, (55, 65, 81), RECT { left: si(ram_x), top: si(s(22.0)), right: si(ram_x + pills.2), bottom: si(s(50.0)) }, &ram_pill(&st.chips), one | DT_CENTER);
    } else if th.sidebar {
        cv.text(st.fonts.small, th.on_accent, RECT { left: si(s(24.0)), top: si(s(24.0)), right: si(s(62.0)), bottom: si(s(62.0)) }, "\u{25B6}", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        cv.text(st.fonts.brand, th.text, RECT { left: si(s(74.0)), top: si(s(22.0)), right: si(s(220.0)), bottom: si(s(48.0)) }, "LeanClip", DT_SINGLELINE);
        cv.text(st.fonts.small, th.muted, RECT { left: si(s(74.0)), top: si(s(47.0)), right: si(s(220.0)), bottom: si(s(64.0)) }, &ver, DT_SINGLELINE);
        let by = hf - s(176.0);
        let line = |i: f32, x: f32| RECT { left: si(s(x)), top: si(by + s(8.0 + 23.0 * i)), right: si(s(200.0)), bottom: si(by + s(34.0 + 23.0 * i)) };
        let chips = &st.chips;
        let get = |i: usize| chips.get(i).map(|c| c.as_str()).unwrap_or("");
        cv.text(st.fonts.bold, th.text, line(0.0, 46.0), get(0), one);
        cv.text(st.fonts.small, th.muted, line(1.0, 30.0), get(1), one);
        cv.text(st.fonts.small, th.muted, line(2.0, 30.0), get(2), one);
        cv.text(st.fonts.small, (196, 181, 253), line(3.0, 30.0), get(3), one);
        cv.text(st.fonts.small, (196, 181, 253), line(4.0, 30.0), get(6), one);
        cv.text(st.fonts.small, th.muted, line(5.0, 42.0), get(7), one);
        if let Some((t, sub)) = PAGES.get(pg as usize) {
            cv.text(st.fonts.title, th.text, RECT { left: si(s(256.0)), top: si(s(20.0)), right: w, bottom: si(s(58.0)) }, t, DT_SINGLELINE);
            cv.text(st.fonts.body, th.muted, RECT { left: si(s(256.0)), top: si(s(58.0)), right: w, bottom: si(s(82.0)) }, sub, DT_SINGLELINE);
        }
    } else if !th.arcade() {
        let get = |i: usize| st.chips.get(i).map(|c| c.as_str()).unwrap_or("");
        cv.text(st.fonts.small, th.on_accent, RECT { left: si(s(22.0)), top: si(s(18.0)), right: si(s(60.0)), bottom: si(s(56.0)) }, "\u{25B6}", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        cv.text(st.fonts.brand, th.text, RECT { left: si(s(72.0)), top: si(s(14.0)), right: w / 2, bottom: si(s(40.0)) }, "LeanClip settings", DT_SINGLELINE);
        cv.text(st.fonts.small, th.muted, RECT { left: si(s(72.0)), top: si(s(40.0)), right: w / 2, bottom: si(s(58.0)) }, &format!("{}  \u{00B7}  {}", get(0), get(1)), one);
        let info = format!("{}  \u{00B7}  {}  \u{00B7}  {}  \u{00B7}  {}", get(3), clip_line(&st.chips), get(2), ver);
        cv.text(st.fonts.small, th.muted, RECT { left: w / 2, top: si(s(24.0)), right: w - si(s(22.0)), bottom: si(s(50.0)) }, &info, one | DT_RIGHT);
    } else {
        let lw = cv.text_width(st.fonts.brand, "LEAN");
        let top = RECT { left: si(s(22.0)), top: si(s(14.0)), right: w, bottom: si(s(58.0)) };
        cv.text(st.fonts.brand, th.text, top, "LEAN", DT_SINGLELINE | DT_VCENTER);
        cv.text(st.fonts.brand, th.accent, RECT { left: top.left + lw, ..top }, "CLIP", DT_SINGLELINE | DT_VCENTER);
        cv.text(st.fonts.mono, th.accent, RECT { left: si(chip.0 + s(24.0)), top: si(s(24.0)), right: si(chip.0 + chip.1), bottom: si(s(50.0)) }, &rec_text, one);
        let info = format!("{}  \u{00B7}  {}  \u{00B7}  {}  \u{00B7}  {}", st.chips.get(3).cloned().unwrap_or_default(), clip_line(&st.chips), st.chips.get(2).cloned().unwrap_or_default(), ver);
        cv.text(st.fonts.mono, th.muted, RECT { left: si(chip.0 + chip.1 + s(16.0)), top: si(s(24.0)), right: w - si(s(22.0)), bottom: si(s(50.0)) }, &info, one | DT_RIGHT);
    }
    for (r, title, p) in &st.cards {
        if !vis(*p) {
            continue;
        }
        let tr = RECT { left: r.left + si(s(18.0)), top: r.top + si(s(15.0)), right: r.right, bottom: r.top + si(s(38.0)) };
        if !th.arcade() {
            cv.text(st.fonts.bold, th.text, tr, title, DT_SINGLELINE);
        } else {
            cv.text(st.fonts.bold, th.muted, tr, &title.to_uppercase(), DT_SINGLELINE);
        }
    }
    for l in st.labels.iter().filter(|l| vis(l.page)) {
        let (f, col, fl) = match l.kind {
            Kind::Muted => (st.fonts.body, th.muted, one),
            Kind::Small => (st.fonts.small, th.muted, one),
            Kind::Text => (st.fonts.body, th.text, one),
            Kind::AccentRight => (st.fonts.bold, th.accent_text, one | DT_RIGHT),
            Kind::TextRight => (st.fonts.body, th.text, one | DT_RIGHT),
            Kind::SmallCenter => (st.fonts.small, th.muted, one | DT_CENTER),
        };
        cv.text(f, col, l.r, &l.text, fl);
    }
    let mono_or = |f: HFONT| if !th.arcade() { f } else { st.fonts.mono };
    if vis(st.gpu_rect.1) {
        cv.text(mono_or(st.fonts.small), th.accent_text, st.gpu_rect.0, &st.gpu, one | DT_RIGHT);
    }
    if vis(st.warn_rect.1) && !st.warn.is_empty() {
        let inset = RECT { left: wr.left + si(s(14.0)), top: wr.top + si(s(9.0)), right: wr.right - si(s(12.0)), bottom: wr.bottom - si(s(6.0)) };
        cv.text(st.fonts.body, th.warn, inset, &st.warn, DT_WORDBREAK | DT_END_ELLIPSIS);
    }
    if vis(st.est_rect.1) {
        cv.text(mono_or(st.fonts.body), th.muted, st.est_rect.0, &st.est, one);
    }
    let note_font = if !th.arcade() { st.fonts.small } else { st.fonts.mono };
    let note_fl = if !th.arcade() { DT_WORDBREAK | DT_END_ELLIPSIS } else { DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS };
    cv.text(note_font, if st.note.1 { th.accent_text } else { th.muted }, st.note_rect.0, &st.note.0, note_fl);
}

/// A new canvas holding the part of the background under a child control.
unsafe fn patch(st: &mut State, child: HWND, w: i32, h: i32) -> Option<Canvas> {
    let mut wr = RECT::default();
    let _ = GetWindowRect(child, &mut wr);
    let mut pt = [POINT { x: wr.left, y: wr.top }];
    MapWindowPoints(None, Some(st.hwnd), &mut pt);
    let mut c = Canvas::new(w, h)?;
    let bg = st.canvas.as_mut()?;
    let _ = GdiFlush();
    let (bw, bh, bpx) = (bg.w, bg.h, bg.px);
    let dst = c.pixels();
    for y in 0..h {
        let sy = pt[0].y + y;
        for x in 0..w {
            let sx = pt[0].x + x;
            dst[(y * w + x) as usize] = if sx >= 0 && sy >= 0 && sx < bw && sy < bh { *bpx.add((sy * bw + sx) as usize) } else { 0x000b1118 };
        }
    }
    Some(c)
}

unsafe fn draw_item(dis: &DRAWITEMSTRUCT) {
    let id = dis.CtlID as i32;
    if dis.CtlType == ODT_COMBOBOX {
        draw_target_item(dis);
        return;
    }
    let (w, h) = (dis.rcItem.right - dis.rcItem.left, dis.rcItem.bottom - dis.rcItem.top);
    let text = get_text(dis.hwndItem);
    let on = GetWindowLongPtrW(dis.hwndItem, GWLP_USERDATA) != 0;
    let pressed = dis.itemState.0 & ODS_SELECTED.0 != 0;
    let focus = dis.itemState.0 & ODS_FOCUS.0 != 0;
    let parent = GetParent(dis.hwndItem).unwrap_or_default();
    // Data from the combos a widget shows (read before borrowing the state).
    let sty = with_st(|st| sty_of(st, id)).flatten();
    let (combo_cur, combo_item, combo_count) = match &sty {
        Some(Sty::Seg(cb, i)) | Some(Sty::Pick(cb, i)) => {
            let c = item(parent, *cb);
            let n = send(c, CB_GETCOUNT, 0, 0);
            (combo_sel(c), if (*i as isize) < n { combo_text(c, *i as isize) } else { String::new() }, n)
        }
        _ => (0, String::new(), 0),
    };
    let (res_i, fps_i) = (combo_sel(item(parent, ID_RES)), combo_sel(item(parent, ID_FPS)));
    with_st(|st| {
        let k = st.k;
        let th = st.th;
        let Some(mut c) = patch(st, dis.hwndItem, w, h) else { return };
        let (wf, hf) = (w as f32, h as f32);
        let full = RECT { left: 0, top: 0, right: w, bottom: h };
        let one = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        let nav = NAVS.iter().position(|&n| n == id).map(|i| i as u8);
        let switch = |c: &mut Canvas, x: f32| {
            let (tw, tth) = (36.0 * k, 20.0 * k);
            let ty = (hf - tth) / 2.0;
            let knob = tth - 6.0 * k;
            if on {
                c.rr(x, ty, tw, tth, tth / 2.0, Fill::HGrad(th.accent, th.accent2), focus.then_some(th.text));
                c.rr(x + tw - 3.0 * k - knob, ty + 3.0 * k, knob, knob, knob, Fill::Solid((255, 255, 255)), None);
            } else {
                c.rr(x, ty, tw, tth, tth / 2.0, Fill::Solid(th.off), Some(if focus { th.accent } else { th.field_edge }));
                c.rr(x + 3.0 * k, ty + 3.0 * k, knob, knob, knob, Fill::Solid(th.knob_off), None);
            }
        };
        match sty {
            Some(Sty::SwitchRight) => {
                switch(&mut c, wf - 36.0 * k);
                c.text(st.fonts.body, th.text, RECT { right: w - (48.0 * k) as i32, ..full }, &text, one);
            }
            Some(Sty::OnOff(a, b)) => {
                c.rr(0.0, hf - 1.0, wf, 1.0, 0.0, Fill::Solid(th.card_edge), None);
                c.text(st.fonts.body, th.text, RECT { right: w - (70.0 * k) as i32, ..full }, &text, one);
                let (word, col, f) = if on { (a, th.text, st.fonts.bold) } else { (b, th.muted, st.fonts.body) };
                c.text(f, if focus { th.accent2 } else { col }, full, word, one | DT_RIGHT);
            }
            Some(Sty::Chip) => {
                let r = hf / 2.0;
                let label = if on { format!("\u{2713} {text}") } else { text.clone() };
                if on {
                    c.rr(0.5, 0.5, wf - 1.0, hf - 1.0, r, Fill::Solid(th.sel), Some(th.accent));
                } else {
                    c.rr(0.5, 0.5, wf - 1.0, hf - 1.0, r, Fill::Solid(th.card), Some(if focus { th.accent } else { th.field_edge }));
                }
                let col = if on { th.accent_text } else { th.muted };
                c.text(if on { st.fonts.small_bold } else { st.fonts.small }, col, full, &label, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
            Some(Sty::VolMenu(i)) => {
                let edge = if focus || pressed { th.accent } else { th.field_edge };
                c.rr(0.5, 0.5, wf - 1.0, hf - 1.0, 6.0 * k, Fill::Solid(th.field), Some(edge));
                let v = st.vol_text.get(i).cloned().unwrap_or_default();
                let label = if w < (50.0 * k) as i32 { "%".to_string() } else { format!("{v}%") };
                let ar = (16.0 * k) as i32;
                c.text(st.fonts.small_bold, th.text, RECT { right: w - ar, ..full }, &label, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                c.text(st.fonts.icon_small, th.muted, RECT { left: w - ar - (4.0 * k) as i32, right: w - (4.0 * k) as i32, ..full }, G_DOWN, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
            Some(Sty::RowButton) => {
                c.rr(0.0, hf - 1.0, wf, 1.0, 0.0, Fill::Solid(th.card_edge), None);
                let col = if focus || pressed { th.accent_text } else { th.text };
                c.text(st.fonts.body, col, RECT { right: w - (24.0 * k) as i32, ..full }, &text, one);
                c.text(st.fonts.icon_small, th.muted, full, G_RIGHT, one | DT_RIGHT);
            }
            Some(Sty::Seg(_, i)) => {
                let sel = combo_cur == i;
                if !th.arcade() {
                    if sel {
                        c.rr(3.0 * k, 3.0 * k, wf - 6.0 * k, hf - 6.0 * k, 7.0 * k, Fill::HGrad(th.accent, th.accent2), None);
                    } else if focus {
                        c.rr(3.0 * k, 3.0 * k, wf - 6.0 * k, hf - 6.0 * k, 7.0 * k, Fill::Solid(th.raised), None);
                    }
                    let (f, col) = if sel { (st.fonts.small_bold, th.on_accent) } else { (st.fonts.small, th.muted) };
                    c.text(f, col, full, &text, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                } else {
                    let (fill, edge, col) = if sel { (th.sel, th.accent, th.accent_text) } else { (th.btn, if focus { th.accent } else { th.btn_edge }, th.text) };
                    c.rr(0.5, 0.5, wf - 1.0, hf - 1.0, 4.0 * k, Fill::Solid(fill), Some(edge));
                    c.text(if sel { st.fonts.small_bold } else { st.fonts.small }, col, full, &text, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                }
            }
            Some(Sty::Pick(cb, i)) => {
                let sel = combo_cur == i && (i as isize) < combo_count;
                if cb == ID_TARGET {
                    let icon = st.target_icons.get(i).copied().unwrap_or_default();
                    if !combo_item.is_empty() {
                        let (t, sub, g) = split_target(&combo_item);
                        let g = if icon.is_invalid() { g.or(Some(G_GRID)) } else { g };
                        paint_card(st, &mut c, w, h, sel, focus, &t, &sub, g, icon);
                    }
                } else {
                    let titles = ["Low", "Standard", "High", "Custom"];
                    let sub = match PRESETS.get(i) {
                        Some(p) => format!("{}p \u{00B7} {} fps", p.2, p.3),
                        None => {
                            let hgt = st.res.get(res_i).copied().unwrap_or(1080);
                            let f = st.fps.get(fps_i).copied().unwrap_or(60);
                            if hgt == 0 { format!("Native \u{00B7} {f} fps") } else { format!("{hgt}p \u{00B7} {f} fps") }
                        }
                    };
                    paint_card(st, &mut c, w, h, sel, focus, titles.get(i).unwrap_or(&""), &sub, None, HICON::default());
                }
            }
            _ if TOGGLES.contains(&id) => {
                switch(&mut c, 0.0);
                c.text(st.fonts.body, th.text, RECT { left: (48.0 * k) as i32, ..full }, &text, one);
            }
            _ if th.tabs && (nav.is_some() || id == ID_CLIPS) => {
                // Top tab: the open one is accent text with a line under it.
                let sel = nav == Some(st.page);
                if sel {
                    c.rr(8.0 * k, hf - 2.0 * k, wf - 16.0 * k, 2.0 * k, 0.0, Fill::Solid(th.accent), None);
                } else if focus {
                    c.rr(4.0 * k, 6.0 * k, wf - 8.0 * k, hf - 12.0 * k, 8.0 * k, Fill::Solid(th.bg), None);
                }
                let (f, col) = if sel { (st.fonts.bold, th.accent_text) } else { (st.fonts.body, th.nav_text) };
                c.text(f, col, full, &text, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
            _ if nav.is_some() || (id == ID_CLIPS && th.sidebar) => {
                // Side menu item with its glyph: the open page is filled.
                let sel = nav == Some(st.page);
                if sel {
                    c.rr(0.0, 0.0, wf, hf, 10.0 * k, Fill::Solid(th.sel), None);
                } else if pressed || focus {
                    c.rr(0.0, 0.0, wf, hf, 10.0 * k, Fill::Solid(th.card), None);
                }
                let g = match nav { Some(0) => G_REC, Some(1) => G_VOL, Some(2) => G_KEYS, _ => G_GRID };
                let col = if sel { th.text } else { th.nav_text };
                c.text(st.fonts.icon, if sel { th.accent_text } else { col }, RECT { left: (14.0 * k) as i32, right: (40.0 * k) as i32, ..full }, &g.to_string(), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                let f = if sel { st.fonts.bold } else { st.fonts.body };
                c.text(f, col, RECT { left: (48.0 * k) as i32, ..full }, &text, one);
            }
            _ if id == ID_OK => {
                let (a, b) = if pressed { (th.accent2, th.accent) } else { (th.accent, th.accent2) };
                c.rr(0.0, 0.0, wf, hf, th.small_radius * 1.2 * k, Fill::HGrad(a, b), focus.then_some(th.text));
                c.text(st.fonts.bold, th.on_accent, full, &text, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
            }
            _ => {
                let fill = if pressed { th.bg } else { th.btn };
                c.rr(0.0, 0.0, wf, hf, th.small_radius * k, Fill::Solid(fill), Some(if focus { th.accent } else { th.btn_edge }));
                let color = if id == ID_CANCEL || id == ID_CHANGEKEY { th.text } else { th.accent_text };
                c.text(st.fonts.body, color, full, &text, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
            }
        }
        let _ = BitBlt(dis.hDC, 0, 0, w, h, Some(c.dc), 0, 0, SRCCOPY);
    });
}

/// A choice card: glyph or logo badge, title and a line under it (tall cards),
/// or just title and line (short cards). Chosen = tinted with an accent edge.
#[allow(clippy::too_many_arguments)]
unsafe fn paint_card(st: &State, c: &mut Canvas, w: i32, h: i32, sel: bool, hot: bool, title: &str, sub: &str, glyph: Option<char>, icon: HICON) {
    let (th, k) = (st.th, st.k);
    let (wf, hf) = (w as f32, h as f32);
    let (fill, edge) = if sel { (th.sel, th.accent) } else { (th.raised, if hot { th.accent2 } else { th.card_edge }) };
    c.rr(0.5, 0.5, wf - 1.0, hf - 1.0, th.small_radius * k, Fill::Solid(fill), Some(edge));
    let x = (14.0 * k) as i32;
    let one = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
    if h as f32 >= 80.0 * k {
        let b = 34.0 * k;
        let has_icon = !icon.is_invalid();
        if !has_icon {
            c.rr(14.0 * k, 14.0 * k, b, b, 8.0 * k, Fill::Solid(if sel { th.raised } else { th.sel }), None);
        }
        let br = RECT { left: x, top: x, right: x + b as i32, bottom: x + b as i32 };
        if has_icon {
            let sz = (28.0 * k) as i32;
            let _ = DrawIconEx(c.dc, x + 3, x + 3, icon, sz, sz, 0, None, DI_NORMAL);
        } else if let Some(g) = glyph {
            c.text(st.fonts.icon, th.accent_text, br, &g.to_string(), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        } else {
            c.text(st.fonts.bold, th.accent_text, br, &initials(title), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }
        c.text(st.fonts.bold, th.text, RECT { left: x, top: (56.0 * k) as i32, right: w - x, bottom: (78.0 * k) as i32 }, title, one);
        c.text(st.fonts.small, th.muted, RECT { left: x, top: (78.0 * k) as i32, right: w - x, bottom: h - (6.0 * k) as i32 }, sub, DT_WORDBREAK | DT_END_ELLIPSIS);
    } else {
        let mid = h / 2;
        let mut x = x;
        if glyph.is_some() || !icon.is_invalid() {
            // Small tile: logo or glyph on the left.
            let b = (28.0 * k) as i32;
            let (bx, by) = ((12.0 * k) as i32, (h - b) / 2);
            if !icon.is_invalid() {
                let _ = DrawIconEx(c.dc, bx, by, icon, b, b, 0, None, DI_NORMAL);
            } else if let Some(g) = glyph {
                c.rr(bx as f32, by as f32, b as f32, b as f32, 7.0 * k, Fill::Solid(if sel { th.raised } else { th.sel }), None);
                c.text(st.fonts.icon, th.accent_text, RECT { left: bx, top: by, right: bx + b, bottom: by + b }, &g.to_string(), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
            x = bx + b + (10.0 * k) as i32;
        }
        c.text(st.fonts.bold, th.text, RECT { left: x, top: (4.0 * k) as i32, right: w - (14.0 * k) as i32, bottom: mid + (2.0 * k) as i32 }, title, DT_SINGLELINE | DT_BOTTOM | DT_END_ELLIPSIS);
        c.text(st.fonts.small, if sel { th.accent_text } else { th.muted }, RECT { left: x, top: mid + (2.0 * k) as i32, right: w - (14.0 * k) as i32, bottom: h }, sub, DT_SINGLELINE | DT_TOP | DT_END_ELLIPSIS);
    }
}

// ------------------------------------------------------------------ hotkey box

fn mods_now() -> u32 {
    unsafe {
        let down = |vk: u16| GetKeyState(vk as i32) < 0;
        let mut m = 0;
        if down(VK_MENU.0) { m |= 1; }
        if down(VK_CONTROL.0) { m |= 2; }
        if down(VK_SHIFT.0) { m |= 4; }
        if down(VK_LWIN.0) || down(VK_RWIN.0) { m |= 8; }
        m
    }
}

unsafe fn key_paint(h: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(h, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    let (w, hh) = (rc.right, rc.bottom);
    with_st(|st| {
        let k = st.k;
        let Some(mut c) = patch(st, h, w, hh) else { return };
        let th = st.th;
        if th.arcade() {
            // Arcade: the hotkey as keyboard keys, the last one lit.
            let parts: Vec<String> = if st.capturing {
                vec![format!("{}PRESS A KEY", mods_prefix(mods_now()).to_uppercase())]
            } else {
                crate::hotkey_name(st.hk_mods, st.hk_vk).split('+').map(|p| p.to_uppercase()).collect()
            };
            let widths: Vec<f32> = parts.iter().map(|p| (c.text_width(st.fonts.cap, p) as f32 + 30.0 * k).max(60.0 * k)).collect();
            let (ch, plus) = (hh as f32 - 6.0 * k, 22.0 * k);
            let mut x = 0.0;
            for (i, wd) in widths.iter().enumerate() {
                let last = i + 1 == widths.len();
                c.rr(x, 5.0 * k, *wd, ch, 7.0 * k, Fill::Solid(th.bg), None);
                c.rr(x, 0.0, *wd, ch, 7.0 * k, Fill::Solid(th.raised), Some(if last { th.accent } else { th.field_edge }));
                x += wd + plus;
            }
            let mut x = 0.0;
            for (i, (p, wd)) in parts.iter().zip(&widths).enumerate() {
                let last = i + 1 == parts.len();
                let r = RECT { left: x as i32, top: 0, right: (x + wd) as i32, bottom: ch as i32 };
                c.text(st.fonts.cap, if last { th.accent_text } else { th.text }, r, p, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                if !last {
                    c.text(st.fonts.body, th.muted, RECT { left: (x + wd) as i32, right: (x + wd + plus) as i32, ..r }, "+", DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                }
                x += wd + plus;
            }
            let _ = BitBlt(hdc, 0, 0, w, hh, Some(c.dc), 0, 0, SRCCOPY);
            return;
        }
        let edge = if st.capturing { th.accent } else { th.field_edge };
        c.rr(0.0, 0.0, w as f32, hh as f32, th.small_radius * 0.8 * k, Fill::Solid(th.field), Some(edge));
        let (text, color) = if st.capturing {
            (format!("{}press a key...", mods_prefix(mods_now())), th.accent)
        } else {
            (crate::hotkey_name(st.hk_mods, st.hk_vk), th.text)
        };
        let tr = RECT { left: (10.0 * k) as i32, top: 0, right: w, bottom: hh };
        c.text(st.fonts.body, color, tr, &text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        let _ = BitBlt(hdc, 0, 0, w, hh, Some(c.dc), 0, 0, SRCCOPY);
    });
    let _ = EndPaint(h, &ps);
}

fn set_capturing(h: HWND, on: bool) {
    let changed = with_st(|st| {
        let c = st.capturing != on;
        st.capturing = on;
        c
    })
    .unwrap_or(false);
    if changed {
        crate::set_hotkey_capture(on);
    }
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
    }
}

unsafe fn focus_save(h: HWND) {
    if let Ok(p) = GetParent(h) {
        let _ = SetFocus(Some(item(p, ID_OK)));
    }
}

unsafe extern "system" fn key_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_GETDLGCODE => LRESULT(DLGC_WANTALLKEYS as isize),
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(h));
            set_capturing(h, true);
            LRESULT(0)
        }
        WM_SETFOCUS => {
            set_capturing(h, true);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            set_capturing(h, false);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u32;
            let mods = mods_now();
            let is_mod = matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
            if vk == VK_TAB.0 as u32 && mods == 0 {
                if let Ok(p) = GetParent(h) {
                    let next = GetNextDlgTabItem(p, Some(h), false).unwrap_or_default();
                    let _ = SetFocus(Some(next));
                }
            } else if vk == VK_ESCAPE.0 as u32 && mods == 0 {
                focus_save(h);
            } else if !is_mod {
                with_st(|st| {
                    st.hk_vk = vk;
                    st.hk_mods = mods;
                });
                focus_save(h);
            }
            let _ = InvalidateRect(Some(h), None, false);
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let _ = InvalidateRect(Some(h), None, false);
            LRESULT(0)
        }
        WM_CHAR | WM_SYSCHAR => LRESULT(0),
        WM_PAINT => {
            key_paint(h);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

// ------------------------------------------------------------------ layout

struct Lay {
    h: HWND,
    hinst: HINSTANCE,
    k: f32,
    font: HFONT,
    labels: Vec<Label>,
    fields: Vec<(RECT, u8)>,
    cards: Vec<(RECT, String, u8)>,
    /// Page the next controls belong to.
    page: u8,
    ctls: Vec<(HWND, u8)>,
    /// Dark combo boxes (off for Daylight).
    dark: bool,
    styles: Vec<(i32, Sty)>,
    panels: Vec<(RECT, u8)>,
    lines: Vec<(RECT, u8)>,
    vals: Vec<(i32, usize, i32)>,
    /// Next id for widgets (segmented parts, cards).
    next: i32,
}

impl Lay {
    fn s(&self, v: i32) -> i32 {
        (v as f32 * self.k).round() as i32
    }
    fn r(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT { left: self.s(x), top: self.s(y), right: self.s(x + w), bottom: self.s(y + h) }
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn ctl(&mut self, class: PCWSTR, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32) -> HWND {
        let t = wide(text);
        let c = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(t.as_ptr()),
            WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
            self.s(x),
            self.s(y),
            self.s(w),
            self.s(h),
            Some(self.h),
            Some(HMENU(id as isize as _)),
            Some(self.hinst),
            None,
        )
        .unwrap_or_default();
        send(c, WM_SETFONT, self.font.0 as usize, 1);
        self.ctls.push((c, self.page));
        c
    }
    fn label(&mut self, text: &str, x: i32, y: i32, w: i32, kind: Kind) -> usize {
        let r = self.r(x, y, w, 30);
        self.labels.push(Label { r, text: text.into(), kind, page: self.page });
        self.labels.len() - 1
    }
    fn line(&mut self, x: i32, y: i32, w: i32) {
        let r = self.r(x, y, w, 1);
        self.lines.push((r, self.page));
    }
    fn panel(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let r = self.r(x, y, w, h);
        self.panels.push((r, self.page));
    }
    /// A combo whose rows (and closed box) are drawn by us; `h` is its closed height.
    unsafe fn combo_sty(&mut self, id: i32, x: i32, y: i32, w: i32, h: i32, sty: Option<Sty>) {
        let st = (CBS_DROPDOWNLIST as u32) | (CBS_OWNERDRAWFIXED as u32) | (CBS_HASSTRINGS as u32) | WS_VSCROLL.0 | WS_TABSTOP.0;
        let c = self.ctl(w!("COMBOBOX"), "", st, x, y, w, 320, id);
        if self.dark {
            let _ = SetWindowTheme(c, w!("DarkMode_CFD"), None);
        }
        send(c, CB_SETITEMHEIGHT, usize::MAX, self.s(h - 6) as isize);
        send(c, CB_SETITEMHEIGHT, 0, self.s(32) as isize);
        let old = SetWindowLongPtrW(c, GWLP_WNDPROC, combo_proc as *const () as usize as isize);
        if old != combo_proc as *const () as usize as isize {
            COMBO_PROC.store(old, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(s) = sty {
            self.styles.push((id, s));
        }
    }
    unsafe fn combo(&mut self, id: i32, x: i32, y: i32, w: i32) {
        self.combo_sty(id, x, y, w, 30, None);
    }
    /// A combo that only holds a value for widgets (segmented control, cards).
    unsafe fn hidden_combo(&mut self, id: i32) {
        let p = self.page;
        self.page = HIDE;
        self.combo(id, 0, 0, 10);
        self.page = p;
    }
    unsafe fn edit(&mut self, id: i32, text: &str, x: i32, y: i32, w: i32, number: bool) {
        self.fields.push((self.r(x, y, w, 30), self.page));
        let st = (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0 | if number { ES_NUMBER as u32 } else { 0 };
        self.ctl(w!("EDIT"), text, st, x + 10, y + 6, w - 18, 19, id);
    }
    unsafe fn button(&mut self, id: i32, text: &str, x: i32, y: i32, w: i32, h: i32) {
        self.ctl(w!("BUTTON"), text, (BS_OWNERDRAW as u32) | WS_TABSTOP.0, x, y, w, h, id);
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn toggle_sty(&mut self, id: i32, text: &str, x: i32, y: i32, w: i32, h: i32, on: bool, sty: Option<Sty>) {
        let c = self.ctl(w!("BUTTON"), text, (BS_OWNERDRAW as u32) | WS_TABSTOP.0, x, y, w, h, id);
        SetWindowLongPtrW(c, GWLP_USERDATA, on as isize);
        if let Some(s) = sty {
            self.styles.push((id, s));
        }
    }
    /// Pill chips that wrap onto new lines; returns the y under the last row.
    unsafe fn chips(&mut self, items: &[(i32, &str, bool)], x: i32, y: i32, w: i32, h: i32, upper: bool) -> i32 {
        let (mut cx, mut cy) = (x, y);
        for (id, text, on) in items {
            let cw = text.chars().count() as i32 * if upper { 8 } else { 7 } + if upper { 28 } else { 44 };
            if cx > x && cx + cw > x + w {
                cx = x;
                cy += h + 8;
            }
            self.toggle_sty(*id, text, cx, cy, cw, h, *on, Some(Sty::Chip));
            cx += cw + 8;
        }
        cy + h
    }
    /// A segmented control choosing items 0.. of combo `combo`.
    unsafe fn seg(&mut self, combo: i32, labels: &[&str], x: i32, y: i32, w: i32, h: i32, grouped: bool) {
        let n = labels.len() as i32;
        if grouped {
            self.fields.push((self.r(x, y, w, h), self.page));
        }
        let gap = if grouped { 0 } else { 8 };
        let bw = (w - gap * (n - 1)) / n;
        for (i, t) in labels.iter().enumerate() {
            let id = self.next;
            self.next += 1;
            self.button(id, t, x + i as i32 * (bw + gap), y, bw, h);
            self.styles.push((id, Sty::Seg(combo, i)));
        }
    }
    /// A card showing item `idx` of combo `combo`; clicking it picks that item.
    unsafe fn pick(&mut self, combo: i32, idx: usize, x: i32, y: i32, w: i32, h: i32) {
        let id = self.next;
        self.next += 1;
        self.button(id, "", x, y, w, h);
        self.styles.push((id, Sty::Pick(combo, idx)));
    }
    /// A slider (0..max). Vertical sliders run bottom (0) to top (max).
    #[allow(clippy::too_many_arguments)]
    unsafe fn slider(&mut self, id: i32, x: i32, y: i32, w: i32, h: i32, pos: u32, max: u32, vertical: bool) {
        let mut icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES };
        let _ = InitCommonControlsEx(&mut icc);
        let orient = if vertical { 0x2 /* TBS_VERT */ } else { 0 };
        let tb = self.ctl(w!("msctls_trackbar32"), "", WS_TABSTOP.0 | 0x10 /* TBS_NOTICKS */ | 0x40 /* TBS_FIXEDLENGTH */ | 0x8 /* TBS_BOTH */ | orient, x, y, w, h, id);
        send(tb, WM_USER + 27 /* TBM_SETTHUMBLENGTH */, self.s(18) as usize, 0);
        send(tb, TBM_SETRANGE, 1, (max << 16) as isize);
        let old = SetWindowLongPtrW(tb, GWLP_WNDPROC, slider_proc as *const () as usize as isize);
        if old != slider_proc as *const () as usize as isize {
            SLIDER_PROC.store(old, std::sync::atomic::Ordering::Relaxed);
        }
        let p = pos.min(max);
        send(tb, TBM_SETPOS, 1, if vertical { max - p } else { p } as isize);
    }
    /// A volume slider for source `i`; its hidden % box keeps the value for saving.
    #[allow(clippy::too_many_arguments)]
    unsafe fn vol(&mut self, i: usize, vol: u32, x: i32, y: i32, w: i32, h: i32, vertical: bool, label: usize) {
        let (sid, eid) = VOLS[i];
        let p = self.page;
        self.page = HIDE;
        self.ctl(w!("EDIT"), &vol.to_string(), ES_NUMBER as u32, 0, 0, 10, 10, eid);
        self.page = p;
        self.slider(sid, x, y, w, h, vol, 200, vertical);
        self.vals.push((sid, label, eid));
    }
    /// The % button of source `i`; `label` (if any) stops being drawn, the button shows the value.
    unsafe fn vol_menu(&mut self, i: usize, label: Option<usize>, x: i32, y: i32, w: i32, h: i32) {
        if let Some(l) = label.and_then(|li| self.labels.get_mut(li)) {
            l.page = HIDE;
        }
        let id = self.next;
        self.next += 1;
        self.button(id, "", x, y, w, h);
        self.styles.push((id, Sty::VolMenu(i)));
    }
    fn card(&mut self, title: &str, x: i32, y: i32, w: i32, bottom: i32) {
        let r = self.r(x, y, w, bottom - y);
        self.cards.push((r, title.into(), self.page));
    }
}

/// What a layout hands back besides the controls.
struct Out {
    w: i32,
    h: i32,
    warn: (RECT, u8),
    est: (RECT, u8),
    gpu: (RECT, u8),
    note: (RECT, u8),
    meter: Option<RECT>,
}

/// Midnight (side menu) and Daylight (tabs along the top): pages of cards.
/// Midnight: Recording (with quality), Audio, Hotkey & saving.
/// Daylight: Record, Quality, Audio, Saving.
unsafe fn layout_pages(l: &mut Lay, cfg: &Config, tabs: bool) -> Out {
    let (mx, mw, top0) = if tabs { (28, 944, 136) } else { (256, 712, 100) };
    let cx = 168;
    let (p_rec, p_q, p_audio, p_save) = if tabs { (0, 1, 2, 3) } else { (0, 0, 1, 2) };
    l.page = ALL;
    if tabs {
        let mut tx = 20;
        for (i, (t, tw)) in [("Record", 84), ("Quality", 84), ("Audio", 72), ("Saving", 78), ("Your clips", 100)].iter().enumerate() {
            l.button(if i < 4 { NAVS[i] } else { ID_CLIPS }, t, tx, 72, *tw, 44);
            tx += tw + 4;
        }
    } else {
        for (i, t) in ["Recording", "Audio", "Hotkey & saving", "Your clips"].iter().enumerate() {
            l.button(if i < 3 { NAVS[i] } else { ID_CLIPS }, t, 16, 92 + 44 * i as i32, 192, 40);
        }
    }

    // What to record: list style, four cards, only-games switch, program lists.
    l.page = p_rec;
    let top = top0;
    l.button(ID_REFRESH, "Refresh", mx + mw - 18 - 300 - 10 - 92, top + 12, 92, 32);
    l.seg(ID_VIEW, &VIEWS, mx + mw - 18 - 300, top + 12, 300, 32, true);
    let gap = 12;
    l.hidden_combo(ID_TARGET);
    // shortcut: tiles for what's open now (rows filled up, max 21); Refresh can't add rows.
    let n = target_list(cfg).0.len().clamp(1, 21) as i32;
    let (cols, th_) = (3, 56);
    let rows = (n + cols - 1) / cols;
    let cy = top + 58;
    l.panel(mx + 18, cy, mw - 36, rows * (th_ + 8) + 8);
    let tw = (mw - 36 - 16 - (cols - 1) * 8) / cols;
    for i in 0..rows * cols {
        l.pick(ID_TARGET, i as usize, mx + 26 + (i % cols) * (tw + 8), cy + 8 + (i / cols) * (th_ + 8), tw, th_);
    }
    let mut y = cy + rows * (th_ + 8) + 8 + 14;
    l.toggle_sty(ID_ONLYGAMES, "Only record while a game is open", mx + 18, y, mw - 36, 30, cfg.only_games, Some(Sty::SwitchRight));
    y += 42;
    l.label("Game programs", mx + 18, y, 150, Kind::Muted);
    l.edit(ID_GAMES, &cfg.games, mx + cx, y, mw - 18 - cx, false);
    y += 40;
    l.label("Hide these", mx + 18, y, 150, Kind::Muted);
    l.edit(ID_HIDDEN, &cfg.hidden_games, mx + cx, y, mw - 18 - cx, false);
    let b_rec = y + 30 + 18;
    l.card("What to record", mx, top, mw, b_rec);

    // Quality: four preset cards, five small boxes, the warning bar.
    l.page = p_q;
    let top = if tabs { top0 } else { b_rec + 16 };
    l.hidden_combo(ID_PRESET);
    let gpu = (l.r(mx + mw - 18 - 380, top + 12, 380, 28), p_q);
    let pw = (mw - 36 - 3 * gap) / 4;
    for i in 0..4 {
        l.pick(ID_PRESET, i, mx + 18 + i as i32 * (pw + gap), top + 50, pw, 58);
    }
    let y = top + 50 + 58 + 18;
    let fw = (mw - 36 - 4 * gap) / 5;
    for (i, (t, id)) in [("Resolution", ID_RES), ("FPS", ID_FPS), ("Bitrate", ID_MBPS), ("Encoder", ID_ENCODER), ("Codec", ID_CODEC)].iter().enumerate() {
        let x = mx + 18 + i as i32 * (fw + gap);
        l.label(t, x, y - 6, fw, Kind::Small);
        l.combo_sty(*id, x, y + 20, fw, 34, (*id == ID_RES || *id == ID_CODEC).then_some(Sty::Short));
    }
    let wy = y + 20 + 34 + 14;
    let warn = (l.r(mx + 18, wy, mw - 36, 40), p_q);
    let b_q = wy + 40 + 16;
    l.card("Quality", mx, top, mw, b_q);

    // Audio: sources with volume bars and the noise panel; tracks as chips.
    l.page = p_audio;
    let top = top0;
    let lw = (mw - 16) * 3 / 5;
    let (rx, rw) = (mx + lw + 16, mw - 16 - lw);
    let mut y = top + 50;
    let combo_w = lw - 36 - 96 - 8 - 52;
    for (i, (name, id, g, vol)) in [
        ("Desktop audio", ID_DESK, G_VOL, cfg.desktop_vol),
        ("Desktop audio 2", ID_DESK2, G_VOL, cfg.desktop2_vol),
        ("Microphone", ID_MIC1, G_MIC, cfg.mic1_vol),
        ("Microphone 2", ID_MIC2, G_MIC, cfg.mic2_vol),
    ]
    .into_iter()
    .enumerate()
    {
        l.combo_sty(id, mx + 18, y, combo_w, 50, Some(Sty::Source(name.into(), g)));
        let li = l.label(&format!("{vol}%"), mx + 18 + combo_w + 8 + 96, y + 10, 52, Kind::TextRight);
        l.vol(i, vol, mx + 18 + combo_w + 8, y + 10, 96, 30, false, li);
        l.vol_menu(i, Some(li), mx + 18 + combo_w + 8 + 96 - 10, y + 11, 66, 28);
        if i < 3 {
            l.line(mx + 18, y + 54, lw - 36);
        }
        y += 58;
    }
    y += 6;
    l.panel(mx + 18, y, lw - 36, 108);
    l.toggle_sty(ID_DENOISE, "Mic noise suppression", mx + 32, y + 10, lw - 64, 30, cfg.noise_suppress, Some(Sty::SwitchRight));
    let li = l.label(&format!("{}%", cfg.denoise_strength), mx + lw - 18 - 14 - 52, y + 44, 52, Kind::AccentRight);
    l.slider(ID_DENOISE_LVL, mx + 26, y + 44, lw - 36 - 16 - 62, 30, cfg.denoise_strength, 100, false);
    l.vals.push((ID_DENOISE_LVL, li, 0));
    l.label("Lower keeps more of your natural voice.", mx + 32, y + 72, lw - 64, Kind::Small);
    let lb = y + 108 + 18;
    let mut y = top + 44;
    l.label("Each one can be muted later in the clip viewer.", rx + 18, y, rw - 36, Kind::Small);
    y += 34;
    y = l.chips(&[(ID_TRACK_GAME, "Game", cfg.track_game), (ID_TRACK_MIC, "Microphone", cfg.track_mic), (ID_TRACK_APPS, "Each app", cfg.track_apps)], rx + 18, y, rw - 36, 32, false);
    y += 16;
    l.line(rx + 18, y, rw - 36);
    y += 10;
    let last = last_clip_tracks(&cfg.folder);
    if !last.is_empty() {
        l.label("In your last clip", rx + 18, y, rw - 36, Kind::Small);
        y += 28;
        for n in last.iter().take(5) {
            l.label(n, rx + 18, y, rw - 36, Kind::Text);
            y += 26;
        }
        y += 6;
        l.line(rx + 18, y, rw - 36);
        y += 10;
    }
    l.toggle_sty(ID_NO_SPOTIFY, "Spotify out of the main mix", rx + 18, y, rw - 36, 30, cfg.excludes("spotify.exe"), Some(Sty::SwitchRight));
    let b_audio = lb.max(y + 30 + 18);
    l.card("Sources", mx, top, lw, b_audio);
    l.card("Separate tracks", rx, top, rw, b_audio);

    // Saving: hotkey, clip length, folder and the rest.
    l.page = p_save;
    let top = top0;
    let mut y = top + 48;
    l.label("Hotkey", mx + 18, y + 2, 150, Kind::Muted);
    l.ctl(w!("LeanClipKey"), "", WS_TABSTOP.0, mx + cx, y, 220, 34, ID_HOTKEY);
    l.label("click to change", mx + cx + 230, y + 2, 140, Kind::Small);
    y += 46;
    l.toggle_sty(ID_HOOK, "Also catch it in games that block hotkeys", mx + 18, y, mw - 36, 30, cfg.hook, Some(Sty::SwitchRight));
    let b = y + 30 + 16;
    l.card("Save clip", mx, top, mw, b);
    let top = b + 16;
    let y = top + 48;
    l.hidden_combo(ID_LENGTH);
    l.seg(ID_LENGTH, &["15 s", "30 s", "1 min", "2 min", "5 min"], mx + 18, y, 420, 34, true);
    l.edit(ID_SECS, &cfg.seconds.to_string(), mx + 18 + 420 + 16, y + 2, 70, true);
    l.label("seconds", mx + 18 + 420 + 16 + 78, y + 2, 90, Kind::Muted);
    let est = (l.r(mx + 18, y + 44, mw - 36, 24), p_save);
    let b = y + 44 + 24 + 14;
    l.card("Clip length", mx, top, mw, b);
    let top = b + 16;
    let mut y = top + 48;
    l.label("Save clips to", mx + 18, y, 150, Kind::Muted);
    l.edit(ID_FOLDER, &cfg.folder, mx + cx, y, mw - 18 - cx - 100, false);
    l.button(ID_BROWSE, "Browse", mx + mw - 18 - 90, y, 90, 30);
    y += 44;
    for (id, t, on) in [
        (ID_CURSOR, "Show the mouse cursor in clips", cfg.cursor),
        (ID_SOUND, "Play a sound when a clip is saved", cfg.sound),
        (ID_AUTOSTART, "Start LeanClip with Windows", cfg.autostart),
        (ID_PHONE, "Watch clips on your phone (same Wi-Fi)", cfg.phone),
    ] {
        l.toggle_sty(id, t, mx + 18, y, mw - 36, 30, on, Some(Sty::SwitchRight));
        y += 38;
    }
    l.label(&phone_note(cfg), mx + 18, y - 8, mw - 36, Kind::Small);
    y += 24;
    y += 6;
    l.button(ID_SHORTCUT, "Create desktop shortcut", mx + 18, y, 230, 38);
    let b_save = y + 38 + 18;
    l.card("Saving", mx, top, mw, b_save);

    // Footer
    l.page = ALL;
    let h = b_rec.max(b_q).max(b_audio).max(b_save) + 16 + 44 + 20 + 16;
    let fy = h - 64;
    if !tabs {
        l.line(224, h - 84, 1000 - 224);
    }
    l.label("Look", mx, fy + 7, 44, Kind::Muted);
    l.combo(ID_THEME, mx + 44, fy + 7, 130);
    let cancel_x = mx + mw - 170 - 10 - 110;
    let note = (l.r(mx + 190, fy, cancel_x - 10 - (mx + 190), 44), ALL);
    l.button(ID_CANCEL, "Cancel", cancel_x, fy, 110, 44);
    l.button(ID_OK, "Save settings", mx + mw - 170, fy, 170, 44);
    Out { w: 1000, h, warn, est, gpu, note, meter: None }
}

/// Arcade: one screen, three columns: keys and buffer, video list, audio mixer.
unsafe fn layout_arcade(l: &mut Lay, cfg: &Config) -> Out {
    const W: i32 = 1060;
    let cws = [320, 340, 328];
    let col = [22, 356, 710];
    l.page = ALL;

    // Column 1: keys, replay buffer, saving.
    let (x, cw) = (col[0], cws[0]);
    let top = 72;
    l.ctl(w!("LeanClipKey"), "", WS_TABSTOP.0, x + 16, top + 42, cw - 32, 60, ID_HOTKEY);
    l.button(ID_CHANGEKEY, "Change key", x + 16, top + 112, 116, 32);
    l.toggle_sty(ID_HOOK, "Games that block keys", x + 16, top + 152, cw - 32, 36, cfg.hook, Some(Sty::OnOff("ON", "OFF")));
    let b = top + 152 + 36 + 10;
    l.card("Save clip", x, top, cw, b);
    let top = b + 14;
    let se = l.ctl(w!("EDIT"), &cfg.seconds.to_string(), (ES_NUMBER as u32) | WS_TABSTOP.0, x + 16, top + 36, 76, 54, ID_SECS);
    let _ = se;
    l.label("seconds", x + 96, top + 58, 120, Kind::Muted);
    let meter = None;
    l.hidden_combo(ID_LENGTH);
    l.seg(ID_LENGTH, &["15s", "30s", "1m", "2m", "5m"], x + 16, top + 104, cw - 32, 32, false);
    let est = (l.r(x + 16, top + 144, cw - 32, 22), ALL);
    let b = top + 144 + 22 + 14;
    l.card("Replay buffer", x, top, cw, b);
    let top = b + 14;
    let mut y = top + 42;
    l.edit(ID_FOLDER, &cfg.folder, x + 16, y, cw - 32 - 84, false);
    l.button(ID_BROWSE, "Browse", x + cw - 16 - 78, y, 78, 30);
    y += 40;
    for (id, t, on) in [(ID_SOUND, "Sound when a clip saves", cfg.sound), (ID_AUTOSTART, "Start with Windows", cfg.autostart), (ID_PHONE, "Watch on phone", cfg.phone)] {
        l.toggle_sty(id, t, x + 16, y, cw - 32, 36, on, Some(Sty::OnOff("ON", "OFF")));
        y += 38;
    }
    l.label(&phone_note(cfg), x + 16, y - 6, cw - 32, Kind::Small);
    y += 24;
    y += 6;
    l.button(ID_SHORTCUT, "Create desktop shortcut", x + 16, y, cw - 32, 34);
    let b0 = y + 34 + 14;
    l.card("Saving", x, top, cw, b0);

    // Column 2: video, as a list of rows.
    let (x, cw) = (col[1], cws[1]);
    let top = 72;
    let mut y = top + 38;
    l.combo_sty(ID_TARGET, x + 16, y, cw - 32, 40, Some(Sty::Row("Record".into())));
    l.hidden_combo(ID_VIEW);
    y += 40;
    l.button(ID_REFRESH, "Rescan open apps", x + 16, y, cw - 32, 40);
    l.styles.push((ID_REFRESH, Sty::RowButton));
    y += 40;
    for (id, t) in [(ID_PRESET, "Quality"), (ID_RES, "Resolution"), (ID_FPS, "Frame rate"), (ID_MBPS, "Bitrate"), (ID_ENCODER, "Encoder"), (ID_CODEC, "Codec")] {
        l.combo_sty(id, x + 16, y, cw - 32, 40, Some(Sty::Row(t.into())));
        y += 40;
    }
    l.toggle_sty(ID_CURSOR, "Mouse cursor", x + 16, y, cw - 32, 40, cfg.cursor, Some(Sty::OnOff("SHOWN", "HIDDEN")));
    y += 40;
    l.toggle_sty(ID_ONLYGAMES, "Only with a game open", x + 16, y, cw - 32, 40, cfg.only_games, Some(Sty::OnOff("ON", "OFF")));
    y += 48;
    for (id, t, v) in [(ID_GAMES, "Games", &cfg.games), (ID_HIDDEN, "Hide", &cfg.hidden_games)] {
        l.label(t, x + 16, y, 80, Kind::Text);
        l.edit(id, v, x + 100, y, cw - 116, false);
        y += 38;
    }
    y += 6;
    let warn = (l.r(x + 16, y, cw - 32, 56), ALL);
    let gpu = (RECT::default(), HIDE);
    let b1 = y + 56 + 14;
    l.card("Video", x, top, cw, b1);

    // Column 3: audio mixer.
    let (x, cw) = (col[2], cws[2]);
    let top = 72;
    let y = top + 40;
    let fw = (cw - 32) / 4;
    for (i, (t, vol)) in [("Desk", cfg.desktop_vol), ("Desk 2", cfg.desktop2_vol), ("Mic", cfg.mic1_vol), ("Mic 2", cfg.mic2_vol)].into_iter().enumerate() {
        let fx = x + 16 + i as i32 * fw;
        l.label(t, fx, y + 132, fw, Kind::SmallCenter);
        let li = l.label(&format!("{vol}%"), fx, y + 150, fw, Kind::SmallCenter);
        l.vol(i, vol, fx + fw / 2 - 16, y, 32, 132, true, li);
        l.vol_menu(i, Some(li), fx + fw / 2 - 32, y + 152, 64, 24);
    }
    let mut y = y + 184;
    l.line(x + 16, y, cw - 32);
    y += 4;
    for (id, t) in [(ID_DESK, "Desk"), (ID_DESK2, "Desk 2"), (ID_MIC1, "Mic"), (ID_MIC2, "Mic 2")] {
        l.combo_sty(id, x + 16, y, cw - 32, 38, Some(Sty::Row(t.into())));
        y += 38;
    }
    y += 10;
    l.label("Noise suppression", x + 16, y, 200, Kind::Text);
    let li = l.label(&format!("{}%", cfg.denoise_strength), x + cw - 16 - 60, y, 60, Kind::AccentRight);
    y += 30;
    l.slider(ID_DENOISE_LVL, x + 8, y, cw - 16, 30, cfg.denoise_strength, 100, false);
    l.vals.push((ID_DENOISE_LVL, li, 0));
    y += 40;
    l.label("TRACKS", x + 16, y, 200, Kind::Small);
    y += 28;
    let y = l.chips(
        &[
            (ID_TRACK_GAME, "Game", cfg.track_game),
            (ID_TRACK_MIC, "Mic", cfg.track_mic),
            (ID_TRACK_APPS, "Each app", cfg.track_apps),
            (ID_NO_SPOTIFY, "Spotify off mix", cfg.excludes("spotify.exe")),
            (ID_DENOISE, "Noise filter", cfg.noise_suppress),
        ],
        x + 16,
        y,
        cw - 32,
        30,
        false,
    );
    let b2 = y + 16;
    l.card("Audio mix", x, top, cw, b2);

    // Footer
    let h = b0.max(b1).max(b2) + 16 + 44 + 20;
    let fy = h - 64;
    l.button(ID_CLIPS, "Your clips", 22, fy, 120, 44);
    l.label("Look", 156, fy + 7, 44, Kind::Muted);
    l.combo(ID_THEME, 200, fy + 7, 130);
    let note = (l.r(346, fy + 4, W - 22 - 150 - 10 - 110 - 10 - 346, 40), ALL);
    l.button(ID_CANCEL, "Cancel", W - 22 - 150 - 10 - 110, fy, 110, 44);
    l.button(ID_OK, "SAVE", W - 22 - 150, fy, 150, 44);
    Out { w: W, h, warn, est, gpu, note, meter }
}

/// Original: the first LeanClip layout, three cards side by side.
unsafe fn layout_original(l: &mut Lay, cfg: &Config) -> Out {
    // Video and Audio get the extra width so long device and window names fit.
    let cws = [320, 440, 450];
    let col = [22, 356, 810];
    l.page = ALL;
    let tog = |l: &mut Lay, id: i32, t: &str, x: i32, y: i32, w: i32, on: bool| l.toggle_sty(id, t, x, y, w, 26, on, None);

    // Column 1: hotkey, buffer, saving.
    let cw = cws[0];
    let x = col[0];
    let top = 76;
    let mut y = top + 48;
    l.ctl(w!("LeanClipKey"), "", WS_TABSTOP.0, x + 16, y, 170, 34, ID_HOTKEY);
    l.label("click to change", x + 194, y + 2, 104, Kind::Small);
    y += 42;
    tog(l, ID_HOOK, "Works in games that block keys", x + 16, y, cw - 32, cfg.hook);
    let bottom = y + 26 + 16;
    l.card("Save clip", x, top, cw, bottom);
    let top = bottom + 14;
    let y = top + 48;
    l.combo(ID_LENGTH, x + 16, y, 150);
    l.edit(ID_SECS, &cfg.seconds.to_string(), x + 174, y, 60, true);
    l.label("sec", x + 242, y, 50, Kind::Muted);
    let est = (l.r(x + 16, y + 38, cw - 32, 22), ALL);
    let bottom = y + 38 + 22 + 14;
    l.card("Replay buffer", x, top, cw, bottom);
    let top = bottom + 14;
    let mut y = top + 48;
    l.edit(ID_FOLDER, &cfg.folder, x + 16, y, cw - 32 - 84, false);
    l.button(ID_BROWSE, "Browse", x + cw - 16 - 78, y, 78, 30);
    y += 40;
    tog(l, ID_CURSOR, "Show mouse cursor", x + 16, y, cw - 32, cfg.cursor);
    y += 32;
    tog(l, ID_SOUND, "Sound when a clip saves", x + 16, y, cw - 32, cfg.sound);
    y += 32;
    tog(l, ID_AUTOSTART, "Start with Windows", x + 16, y, cw - 32, cfg.autostart);
    y += 32;
    tog(l, ID_PHONE, "Watch clips on your phone", x + 16, y, cw - 32, cfg.phone);
    y += 26;
    l.label(&phone_note(cfg), x + 16, y, cw - 32, Kind::Small);
    y += 34;
    l.button(ID_SHORTCUT, "Create desktop shortcut", x + 16, y, cw - 32, 36);
    let b0 = y + 36 + 16;
    l.card("Saving", x, top, cw, b0);

    // Column 2: video.
    let cw = cws[1];
    let x = col[1];
    let (lw, cx) = (96, 114);
    let cwid = cw - cx - 16;
    let top = 76;
    let mut y = top + 48;
    l.label("Show", x + 16, y, lw, Kind::Muted);
    l.combo(ID_VIEW, x + cx, y, cwid);
    y += 40;
    l.label("Record", x + 16, y, lw, Kind::Muted);
    l.combo(ID_TARGET, x + cx, y, cwid - 62);
    l.button(ID_REFRESH, "Scan", x + cx + cwid - 56, y, 56, 30);
    y += 40;
    tog(l, ID_ONLYGAMES, "Only while a game is open", x + 16, y, cw - 32, cfg.only_games);
    y += 34;
    l.label("Games", x + 16, y, lw, Kind::Muted);
    l.edit(ID_GAMES, &cfg.games, x + cx, y, cwid, false);
    y += 40;
    l.label("Hide", x + 16, y, lw, Kind::Muted);
    l.edit(ID_HIDDEN, &cfg.hidden_games, x + cx, y, cwid, false);
    for (text, id) in [("Quality", ID_PRESET), ("Resolution", ID_RES), ("Frame rate", ID_FPS), ("Bitrate", ID_MBPS), ("Encoder", ID_ENCODER), ("Codec", ID_CODEC)] {
        y += 40;
        l.label(text, x + 16, y, lw, Kind::Muted);
        l.combo(id, x + cx, y, cwid);
    }
    y += 36;
    let gpu = (l.r(x + 16, y, cw - 32, 20), ALL);
    y += 24;
    let warn = (l.r(x + 16, y, cw - 32, 84), ALL);
    let b1 = y + 84 + 12;
    l.card("Video", x, top, cw, b1);

    // Column 3: audio, volumes typed in as %.
    let cw = cws[2];
    let x = col[2];
    let top = 76;
    let mut y = top + 48;
    for (i, (text, id, vid, vol)) in [
        ("Desktop", ID_DESK, ID_DESKVOL, cfg.desktop_vol),
        ("Desktop 2", ID_DESK2, ID_DESK2VOL, cfg.desktop2_vol),
        ("Mic 1", ID_MIC1, ID_MIC1VOL, cfg.mic1_vol),
        ("Mic 2", ID_MIC2, ID_MIC2VOL, cfg.mic2_vol),
    ]
    .into_iter()
    .enumerate()
    {
        l.label(text, x + 16, y, 84, Kind::Muted);
        let combo = cw - 104 - 16 - 48 - 4 - 18 - 8;
        l.combo(id, x + 104, y, combo);
        l.edit(vid, &vol.to_string(), x + 108 + combo, y, 48, true);
        l.vol_menu(i, None, x + 158 + combo, y, 34, 30);
        y += 40;
    }
    l.label("Separate tracks:", x + 16, y, cw - 32, Kind::Small);
    y += 26;
    tog(l, ID_TRACK_GAME, "Game", x + 16, y, 130, cfg.track_game);
    tog(l, ID_TRACK_MIC, "Mic", x + 150, y, 140, cfg.track_mic);
    y += 32;
    tog(l, ID_TRACK_APPS, "Each app playing sound", x + 16, y, cw - 32, cfg.track_apps);
    y += 32;
    tog(l, ID_NO_SPOTIFY, "Spotify out of All audio", x + 16, y, cw - 32, cfg.excludes("spotify.exe"));
    y += 32;
    tog(l, ID_DENOISE, "Mic noise suppression", x + 16, y, cw - 32, cfg.noise_suppress);
    y += 32;
    l.slider(ID_DENOISE_LVL, x + 10, y, cw - 80, 30, cfg.denoise_strength, 100, false);
    let li = l.label(&format!("{}%", cfg.denoise_strength), x + cw - 64, y, 50, Kind::Muted);
    l.vals.push((ID_DENOISE_LVL, li, 0));
    let b2 = y + 30 + 16;
    l.card("Audio", x, top, cw, b2);

    // Footer
    const W: i32 = 1282;
    let h = b0.max(b1).max(b2) + 16 + 44 + 20;
    let fy = h - 64;
    l.button(ID_CLIPS, "Your clips", 22, fy, 120, 44);
    l.label("Look", 156, fy + 7, 44, Kind::Muted);
    l.combo(ID_THEME, 200, fy + 7, 130);
    let note = (l.r(346, fy, W - 22 - 150 - 10 - 110 - 10 - 346, 44), ALL);
    l.button(ID_CANCEL, "Cancel", W - 22 - 150 - 10 - 110, fy, 110, 44);
    l.button(ID_OK, "Save", W - 22 - 150, fy, 150, 44);
    Out { w: W, h, warn, est, gpu, note, meter: None }
}

pub fn open(tray: HWND, cfg: &Config, status: &str, ram_mb: f64) {
    unsafe {
        if let Some(h) = hwnd() {
            let _ = ShowWindow(h, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(h);
            return;
        }
        let th = theme_of(cfg);
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("LeanClipSettings");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: crate::app_icon(32),
            ..Default::default()
        };
        RegisterClassW(&wc); // fails harmlessly if already registered
        let kc = WNDCLASSW {
            lpfnWndProc: Some(key_proc),
            hInstance: hinst,
            lpszClassName: w!("LeanClipKey"),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&kc);

        let dpi = GetDpiForSystem();
        let k = dpi as f32 / 96.0;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("LeanClip settings"), style, 0, 0, 100, 100, None, None, Some(hinst), None) else {
            return;
        };
        // Dark title bar in the background colour.
        let dark: i32 = (!th.light) as i32;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let cap = cref(if th.paged() { th.side } else { th.bg });
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &cap as *const _ as _, 4);
        let edge = cref(th.card_edge);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &edge as *const _ as _, 4);

        let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as _), 0, dpi);
        let mk_font = |px: i32, weight: i32, face: &str| {
            let mut lf = ncm.lfMessageFont;
            lf.lfHeight = -((px as f32 * k).round() as i32);
            lf.lfWeight = weight;
            // Glyphs: plain smoothing (ClearType tints thin icon lines).
            lf.lfQuality = if face.starts_with("Segoe MDL2") { ANTIALIASED_QUALITY } else { CLEARTYPE_QUALITY };
            lf.lfFaceName = [0; 32];
            for (i, c) in face.encode_utf16().take(31).enumerate() {
                lf.lfFaceName[i] = c;
            }
            CreateFontIndirectW(&lf)
        };
        let arcade = th.arcade();
        let fonts = Fonts {
            body: mk_font(if arcade { 16 } else { 15 }, 400, th.face),
            bold: mk_font(16, 600, th.face),
            title: mk_font(26, 700, th.face),
            small: mk_font(13, 400, th.face),
            brand: mk_font(if arcade { 32 } else { 20 }, 700, th.face),
            mono: mk_font(13, 400, th.mono),
            small_bold: mk_font(13, 600, th.face),
            icon: mk_font(16, 400, "Segoe MDL2 Assets"),
            icon_small: mk_font(11, 400, "Segoe MDL2 Assets"),
            big: mk_font(50, 700, th.face),
            cap: mk_font(20, 500, th.mono),
        };

        let mut fps: Vec<u32> = FPS.to_vec();
        if !fps.contains(&cfg.fps) {
            fps.push(cfg.fps);
        }
        let mut mbps: Vec<u32> = MBPS.to_vec();
        if !mbps.contains(&cfg.mbps) {
            mbps.push(cfg.mbps);
            mbps.sort();
        }
        let mut res: Vec<(u32, String)> = RES.iter().map(|r| (r.0, r.1.to_string())).collect();
        if !res.iter().any(|r| r.0 == cfg.height) {
            res.insert(res.len() - 1, (cfg.height, format!("{}p", cfg.height)));
        }
        let gpu_tech = devices::gpu_name().map(|g| g.1).unwrap_or("GPU");

        let mut l = Lay { h, hinst, k, font: fonts.body, labels: vec![], fields: vec![], cards: vec![], page: ALL, ctls: vec![], dark: !th.light, styles: vec![], panels: vec![], lines: vec![], vals: vec![], next: 200 };
        let lo = if th.paged() {
            layout_pages(&mut l, cfg, th.tabs)
        } else if th.arcade() {
            layout_arcade(&mut l, cfg)
        } else {
            layout_original(&mut l, cfg)
        };

        let chips = vec![
            status.to_string(),
            format!("{} saves a clip", crate::hotkey_name(cfg.hk_mods, cfg.hk_vk)),
            format!("{gpu_tech} encoder"),
            format!("App RAM {ram_mb:.1} MB"),
            crate::hotkey_name(cfg.hk_mods, cfg.hk_vk),
            cfg.seconds.to_string(),
        ];
        let (clip, bufs) = clip_text(ram_mb, crate::clip_buffer_mb());
        let chips = [chips, vec![clip, bufs]].concat();

        // Size and centre the window.
        let (cw_px, ch_px) = (l.s(lo.w), l.s(lo.h));
        let mut r = RECT { left: 0, top: 0, right: cw_px, bottom: ch_px };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let x = work.left + ((work.right - work.left - ww) / 2).max(0);
        let wy = work.top + ((work.bottom - work.top - wh) / 2).max(0);
        let _ = SetWindowPos(h, None, x, wy, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);

        let combo_w = l.s(520);
        let fonts_big = fonts.big;
        ST.with(|st| {
            *st.borrow_mut() = Some(State {
                update: false,
                vol_text: [cfg.desktop_vol, cfg.desktop2_vol, cfg.mic1_vol, cfg.mic2_vol].map(|v| v.to_string()),
                hwnd: h,
                tray,
                k,
                th,
                page: 0,
                ctls: std::mem::take(&mut l.ctls),
                status: status.to_string(),
                ram: ram_mb,
                win_mb: None,
                field_brush: CreateSolidBrush(cref(th.field)),
                card_brush: CreateSolidBrush(cref(th.card)),
                view: cfg.target_view.min(2),
                vals: std::mem::take(&mut l.vals),
                styles: std::mem::take(&mut l.styles),
                panels: std::mem::take(&mut l.panels),
                lines: std::mem::take(&mut l.lines),
                meter: lo.meter,
                meter_n: 0,
                panel_brush: CreateSolidBrush(cref(th.raised)),
                canvas: Canvas::new(cw_px, ch_px),
                icon: crate::app_icon((52.0 * k).round() as i32),
                cards: std::mem::take(&mut l.cards),
                fields: std::mem::take(&mut l.fields),
                labels: std::mem::take(&mut l.labels),
                warn_rect: lo.warn,
                est_rect: lo.est,
                gpu_rect: lo.gpu,
                note_rect: lo.note,
                warn: String::new(),
                est: String::new(),
                gpu: String::new(),
                note: (if !th.arcade() { "Closes fully when you're done: no RAM while you play.".into() } else { format!("Clips \u{2192} {}", cfg.folder) }, false),
                chips,
                hk_vk: cfg.hk_vk,
                hk_mods: cfg.hk_mods,
                capturing: false,
                targets: vec![],
                target_icons: vec![],
                res: res.iter().map(|r| r.0).collect(),
                fps: fps.clone(),
                mbps: mbps.clone(),
                desk: vec![],
                mic: vec![],
                base: cfg.clone(),
                fonts,
            })
        });

        // Fill lists.
        send(item(h, ID_TARGET), CB_SETDROPPEDWIDTH, combo_w as usize, 0);
        fill_targets(h);
        combo_fill(item(h, ID_VIEW), &VIEWS.map(String::from), cfg.target_view.min(2) as usize);
        combo_fill(item(h, ID_THEME), &LOOKS.map(String::from), THEMES.iter().position(|t| t.name == th.name).unwrap_or(0));
        let mut presets: Vec<String> = PRESETS.iter().map(|p| p.1.to_string()).collect();
        presets.push("Custom - your own settings".into());
        combo_fill(item(h, ID_PRESET), &presets, preset_index(cfg.height, cfg.fps, cfg.mbps));
        let res_sel = res.iter().position(|r| r.0 == cfg.height).unwrap_or(3);
        combo_fill(item(h, ID_RES), &res.iter().map(|r| r.1.clone()).collect::<Vec<_>>(), res_sel);
        combo_fill(item(h, ID_FPS), &fps.iter().map(|f| f.to_string()).collect::<Vec<_>>(), fps.iter().position(|&f| f == cfg.fps).unwrap_or(2));
        combo_fill(item(h, ID_MBPS), &mbps.iter().map(|m| format!("{m}M")).collect::<Vec<_>>(), mbps.iter().position(|&m| m == cfg.mbps).unwrap_or(4));
        combo_fill(item(h, ID_ENCODER), &["GPU".to_string(), "CPU".to_string()], if cfg.gpu { 0 } else { 1 });
        combo_fill(item(h, ID_CODEC), &["H264".to_string(), "H265 (HEVC)".to_string()], if cfg.hevc { 1 } else { 0 });
        let mut lengths: Vec<String> = LENGTHS.iter().map(|l| l.1.to_string()).collect();
        lengths.push("Custom".into());
        combo_fill(item(h, ID_LENGTH), &lengths, LENGTHS.iter().position(|l| l.0 == cfg.seconds).unwrap_or(LENGTHS.len()));

        let (dl, dv) = audio_list(true, &[&cfg.desktop_audio, &cfg.desktop_audio2]);
        combo_fill(item(h, ID_DESK), &dl, dv.iter().position(|v| v == &cfg.desktop_audio).unwrap_or(0));
        combo_fill(item(h, ID_DESK2), &dl, dv.iter().position(|v| v == &cfg.desktop_audio2).unwrap_or(0));
        let (ml, mv) = audio_list(false, &[&cfg.mic1, &cfg.mic2]);
        combo_fill(item(h, ID_MIC1), &ml, mv.iter().position(|v| v == &cfg.mic1).unwrap_or(0));
        combo_fill(item(h, ID_MIC2), &ml, mv.iter().position(|v| v == &cfg.mic2).unwrap_or(0));
        for id in [ID_DESK, ID_DESK2, ID_MIC1, ID_MIC2] {
            send(item(h, id), CB_SETDROPPEDWIDTH, l.s(380) as usize, 0);
        }
        for id in [ID_VIEW, ID_PRESET, ID_RES, ID_FPS, ID_MBPS, ID_ENCODER, ID_CODEC] {
            send(item(h, id), CB_SETDROPPEDWIDTH, l.s(240) as usize, 0);
        }
        if th.arcade() {
            send(item(h, ID_SECS), WM_SETFONT, fonts_big.0 as usize, 1);
        }
        with_st(|st| {
            st.desk = dv;
            st.mic = mv;
        });
        show_page(h, 0);
        refresh(h);
        check_update(h);

        let _ = ShowWindow(h, SW_SHOWNORMAL);
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
        let _ = SetFocus(Some(item(h, ID_OK)));
        // Live RAM figures; the timer dies with the window, so closed = no cost.
        let _ = SetTimer(Some(h), TIMER_RAM, 1000, None);
    }
}

const TIMER_RAM: usize = 7;

/// ("Clipping RAM 37.3 MB", "buffer 9.1 MB"), or ("Clipping RAM: not recording", "").
fn clip_text(clip_mb: f64, buf_mb: Option<f64>) -> (String, String) {
    match buf_mb {
        // The buffer is always in RAM even when Windows trims it out of the working set.
        Some(b) => (format!("Clipping RAM {:.1} MB", clip_mb.max(b)), format!("buffer {b:.1} MB")),
        None => ("Clipping RAM: not recording".into(), String::new()),
    }
}

/// "Clipping RAM 37.3 MB (buffer 9.1 MB)" on one line.
fn clip_line(chips: &[String]) -> String {
    let get = |i: usize| chips.get(i).map(|c| c.as_str()).unwrap_or("");
    if get(7).is_empty() { get(6).to_string() } else { format!("{} ({})", get(6), get(7)) }
}

/// Once a second while open: App RAM = all of LeanClip now (this window
/// included); Clipping RAM = that minus what this window added.
unsafe fn ram_tick(h: HWND) {
    let total = crate::mem_usage().0 as f64 / 1048576.0;
    let buf = crate::clip_buffer_mb();
    with_st(|st| {
        // shortcut: the window's share is measured once, on the first tick; later window growth counts as clipping.
        let win = *st.win_mb.get_or_insert((total - st.ram).max(0.0));
        let app = format!("App RAM {total:.1} MB");
        let (clip, bufs) = clip_text((total - win).max(0.0), buf);
        if st.chips[3] != app || st.chips[6] != clip || st.chips[7] != bufs {
            st.chips[3] = app;
            st.chips[6] = clip;
            st.chips[7] = bufs;
            render(st);
            let _ = InvalidateRect(Some(h), None, false);
        }
    });
}

/// The strength slider in the theme's colours: a thin track, filled up to the
/// knob in the accent, and a round accent knob.
unsafe fn slider_draw(cd: &NMCUSTOMDRAW) -> isize {
    if cd.dwDrawStage == CDDS_PREPAINT {
        return CDRF_NOTIFYITEMDRAW as isize;
    }
    if cd.dwDrawStage != CDDS_ITEMPREPAINT {
        return CDRF_DODEFAULT as isize;
    }
    let id = cd.hdr.idFrom as i32;
    let vert = is_vertical(cd.hdr.hwndFrom);
    let Some((th, k, bg)) = with_st(|s| (s.th, s.k, slider_bg(s, id))) else { return CDRF_DODEFAULT as isize };
    let col = if id == VOLS[2].0 || id == VOLS[3].0 { th.mic } else { th.accent };
    let r = cd.rc;
    match cd.dwItemSpec as u32 {
        TBCD_CHANNEL => {
            let mut thumb = RECT::default();
            send(cd.hdr.hwndFrom, WM_USER + 25 /* TBM_GETTHUMBRECT */, 0, &mut thumb as *mut _ as isize);
            if vert {
                // A thick bar, lit from the bottom up to the slider's value.
                let bw = (10.0 * k).round() as i32;
                let x0 = (r.left + r.right) / 2 - bw / 2;
                let hh = r.bottom - r.top;
                if let Some(mut c) = Canvas::new(bw, hh) {
                    c_fill(&c, bw, hh, bg);
                    let mid = ((thumb.top + thumb.bottom) / 2 - r.top).clamp(0, hh) as f32;
                    c.rr(0.0, 0.0, bw as f32, hh as f32, bw as f32 / 2.0, Fill::Solid(th.off), None);
                    c.rr(0.0, mid, bw as f32, hh as f32 - mid, bw as f32 / 2.0, Fill::Solid(col), None);
                    let _ = BitBlt(cd.hdc, x0, r.top, bw, hh, Some(c.dc), 0, 0, SRCCOPY);
                }
            } else {
                let th_px = (6.0 * k).round().max(2.0) as i32;
                let ww = r.right - r.left;
                let cy = (r.top + r.bottom) / 2;
                if let Some(mut c) = Canvas::new(ww, th_px) {
                    c_fill(&c, ww, th_px, bg);
                    let mid = ((thumb.left + thumb.right) / 2 - r.left).clamp(0, ww) as f32;
                    c.rr(0.0, 0.0, ww as f32, th_px as f32, th_px as f32 / 2.0, Fill::Solid(th.off), None);
                    c.rr(0.0, 0.0, mid, th_px as f32, th_px as f32 / 2.0, Fill::Solid(col), None);
                    let _ = BitBlt(cd.hdc, r.left, cy - th_px / 2, ww, th_px, Some(c.dc), 0, 0, SRCCOPY);
                }
            }
            CDRF_SKIPDEFAULT as isize
        }
        TBCD_THUMB => {
            if vert {
                return CDRF_SKIPDEFAULT as isize; // faders show only the lit bar
            }
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            if let Some(mut c) = Canvas::new(w, h) {
                c_fill(&c, w, h, bg);
                let d = (w as f32).min(h as f32) * 0.9;
                c.rr((w as f32 - d) / 2.0, (h as f32 - d) / 2.0, d, d, d / 2.0, Fill::Solid(col), Some(if th.light { (255, 255, 255) } else { th.text }));
                let _ = BitBlt(cd.hdc, r.left, r.top, w, h, Some(c.dc), 0, 0, SRCCOPY);
            }
            CDRF_SKIPDEFAULT as isize
        }
        _ => CDRF_DODEFAULT as isize,
    }
}

static SLIDER_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Slider position under the mouse: along the bar, inside half a thumb at each end.
unsafe fn slider_pos_at(h: HWND, lp: LPARAM) -> isize {
    let (mx, my) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    let mut thumb = RECT::default();
    send(h, WM_USER + 25 /* TBM_GETTHUMBRECT */, 0, &mut thumb as *mut _ as isize);
    let max = send(h, WM_USER + 2 /* TBM_GETRANGEMAX */, 0, 0);
    let (pos, half, len) = if is_vertical(h) {
        let half = (thumb.bottom - thumb.top) / 2;
        (my, half, rc.bottom - 2 * half)
    } else {
        let half = (thumb.right - thumb.left) / 2;
        (mx, half, rc.right - 2 * half)
    };
    let f = ((pos - half) as f32 / len.max(1) as f32).clamp(0.0, 1.0);
    (f * max as f32).round() as isize
}

unsafe extern "system" fn slider_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let old: WNDPROC = std::mem::transmute(SLIDER_PROC.load(std::sync::atomic::Ordering::Relaxed));
    let dragging = GetCapture() == h;
    match msg {
        WM_LBUTTONDOWN | WM_MOUSEMOVE if msg == WM_LBUTTONDOWN || dragging => {
            if msg == WM_LBUTTONDOWN {
                let _ = SetFocus(Some(h));
                SetCapture(h);
            }
            send(h, TBM_SETPOS, 1, slider_pos_at(h, lp));
            if let Ok(p) = GetParent(h) {
                let m = if is_vertical(h) { WM_VSCROLL } else { WM_HSCROLL };
                send(p, m, 5 /* TB_THUMBTRACK */, h.0 as isize);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP if dragging => {
            let _ = ReleaseCapture();
            LRESULT(0)
        }
        _ => CallWindowProcW(old, h, msg, wp, lp),
    }
}

/// What a slider sits on: the noise panel (Midnight, Daylight) or a card.
fn slider_bg(st: &State, id: i32) -> Rgb {
    if id == ID_DENOISE_LVL && st.th.paged() { st.th.raised } else { st.th.card }
}

fn is_slider(id: i32) -> bool {
    id == ID_DENOISE_LVL || VOLS.iter().any(|v| v.0 == id)
}

/// Repaint the window and every control (widgets show other controls' values).
unsafe fn redraw_all(h: HWND) {
    let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
}

/// Midnight: show one page's controls and hide the rest (Arcade has only page 0).
unsafe fn show_page(h: HWND, page: u8) {
    let Some(ctls) = with_st(|st| {
        st.page = page;
        render(st);
        st.ctls.clone()
    }) else { return };
    for (c, p) in ctls {
        let _ = ShowWindow(c, if p == ALL || p == page { SW_SHOWNA } else { SW_HIDE });
    }
    let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE);
}

/// Reopen the window in the other look, keeping what's been changed but not saved.
/// Newest release tag on GitHub, read with Windows' own curl.exe (no window).
fn latest_tag() -> Option<String> {
    use std::os::windows::process::CommandExt;
    let api = "https://api.github.com/repos/Tomski889/LeanClip/releases/latest";
    let out = std::process::Command::new("curl.exe")
        .args(["-s", "-m", "6", "-H", "User-Agent: LeanClip", api])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .ok()?;
    let body = String::from_utf8_lossy(&out.stdout);
    let i = body.find("\"tag_name\"")?;
    let rest = &body[i + 10..];
    let a = rest.find('"')? + 1;
    let b = a + rest[a..].find('"')?;
    Some(rest[a..b].to_string())
}

/// "v1.2.3" -> (1, 2, 3); missing parts count as 0.
fn version_of(t: &str) -> (u32, u32, u32) {
    let mut p = t.trim_start_matches('v').split('.').map(|x| x.trim().parse::<u32>().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

unsafe fn check_update(h: HWND) {
    let hw = h.0 as isize;
    std::thread::spawn(move || {
        let Some(tag) = latest_tag() else { return };
        if version_of(&tag) <= version_of(env!("CARGO_PKG_VERSION")) {
            return;
        }
        let b = Box::into_raw(Box::new(tag));
        if PostMessageW(Some(HWND(hw as _)), WM_UPDATE, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b)); // window already closed
        }
    });
}

#[test]
fn versions_compare() {
    assert!(version_of("v0.1.1") > version_of("0.1.0"));
    assert!(version_of("v0.2") > version_of("0.1.9"));
    assert!(version_of("v0.1.0") <= version_of("0.1.0"));
}

/// Rebuild the window in the picked look (or the same look when `force`, after
/// Refresh found more apps than tiles), keeping unsaved edits.
/// The line under the phone switch: the address to type on the phone.
fn phone_note(cfg: &Config) -> String {
    if cfg.phone {
        crate::phone::link(&cfg.phone_key)
    } else {
        "Off: nothing is shared".into()
    }
}

unsafe fn switch_theme(h: HWND, force: bool) {
    let Some((tray, mut c)) = collect(h) else { return };
    let Some((status, ram)) = with_st(|s| (s.status.clone(), s.ram)) else { return };
    let i = send(item(h, ID_THEME), CB_GETCURSEL, 0, 0);
    let Some(t) = THEMES.get(i as usize) else { return };
    if t.name == c.theme {
        if force {
            let _ = DestroyWindow(h);
            open(tray, &c, &status, ram);
        }
        return;
    }
    c.theme = t.name.into();
    // The look is kept at once, even if these settings are cancelled.
    let b = Box::into_raw(Box::new(c.theme.clone()));
    let _ = PostMessageW(Some(tray), crate::WM_APP_THEME, WPARAM(0), LPARAM(b as isize));
    let _ = DestroyWindow(h);
    open(tray, &c, &status, ram);
}

/// Recompute the warning / estimate / GPU lines and repaint.
unsafe fn refresh(h: HWND) {
    let (height, fps, mbps) = quality(h);
    send(item(h, ID_PRESET), CB_SETCURSEL, preset_index(height, fps, mbps), 0);
    let gpu = combo_sel(item(h, ID_ENCODER)) == 0;
    let mut heavy = Vec::new();
    if height > 1080 || height == 0 {
        heavy.push(if height == 0 { "native resolution".to_string() } else { format!("{height}p") });
    }
    if fps > 60 {
        heavy.push(format!("{fps} FPS"));
    }
    if mbps > 25 {
        heavy.push(format!("{mbps}M"));
    }
    let arcade = with_st(|st| st.th.arcade()).unwrap_or(false);
    let mut warn = String::new();
    if !heavy.is_empty() && arcade {
        warn = format!("\u{26A0}  {}: above 1080p60. May stutter on busy PCs.", heavy.join(", "));
    } else if !heavy.is_empty() {
        warn = format!(
            "\u{26A0}  {} is above 1080p / 60 FPS / 25M. A smooth 1080p clip beats a choppy one.",
            heavy.join(", ")
        );
    }
    if !gpu {
        warn = format!("{warn}{}\u{26A0}  CPU encoding takes processor time from the game. GPU is recommended.", if warn.is_empty() { "" } else { " " });
    }
    let gpu_text = if gpu { gpu_label() } else { "Uses the processor".to_string() };
    let secs: u32 = get_text(item(h, ID_SECS)).trim().parse().unwrap_or(0);
    let mb = mbps as f64 * secs as f64 / 8.0 + secs as f64 * 0.024;
    let est = if arcade {
        format!("\u{2248} {:.0} MB RAM  ({mbps}M x {secs}s)", mb.ceil())
    } else {
        format!("Replay buffer: about {:.0} MB of RAM  ({} Mbit/s x {} s + audio)", mb.ceil(), mbps, secs)
    };
    with_st(|st| {
        st.warn = warn;
        st.gpu = gpu_text;
        st.est = est;
        st.meter_n = LENGTHS.iter().filter(|l| l.0 <= secs).count().max(1);
        render(st);
    });
    redraw_all(h);
}

unsafe fn fill_targets(h: HWND) {
    let Some(mut cfg) = with_st(|s| s.base.clone()) else { return };
    // Use what's typed in the fields now, so Refresh applies a new game or hide at once.
    cfg.games = get_text(item(h, ID_GAMES)).trim().to_string();
    cfg.hidden_games = get_text(item(h, ID_HIDDEN)).trim().to_string();
    let (labels, vals, keys, sel) = target_list(&cfg);
    let icons: Vec<HICON> = keys
        .iter()
        .map(|k| if k.is_empty() { None } else { crate::gameinfo::load(k).and_then(|p| crate::gameinfo::hicon(&p)) }.unwrap_or_default())
        .collect();
    combo_fill(item(h, ID_TARGET), &labels, sel);
    with_st(|s| {
        for i in s.target_icons.drain(..) {
            if !i.is_invalid() {
                let _ = DestroyIcon(i);
            }
        }
        s.target_icons = icons;
        s.targets = vals;
    });
}

/// One row of the Record list: logo + name, drawn in the dark theme.
unsafe fn combo_text(c: HWND, i: isize) -> String {
    let n = send(c, CB_GETLBTEXTLEN, i as usize, 0).max(0) as usize;
    let mut buf = vec![0u16; n + 1];
    send(c, CB_GETLBTEXT, i as usize, buf.as_mut_ptr() as isize);
    from_wide(&buf)
}

/// One row of a dropped-down list, drawn in the window's look: roomy, with a
/// rounded highlight on the row under the mouse.
unsafe fn draw_target_item(dis: &DRAWITEMSTRUCT) {
    if dis.itemState.0 & ODS_COMBOBOXEDIT.0 != 0 {
        return; // the closed box is painted by combo_proc
    }
    let r = dis.rcItem;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let selected = dis.itemState.0 & ODS_SELECTED.0 != 0;
    let id = dis.CtlID as i32;
    let text = if dis.itemID == u32::MAX { String::new() } else { combo_text(dis.hwndItem, dis.itemID as isize) };
    with_st(|st| {
        let (th, k) = (st.th, st.k);
        let Some(c) = Canvas::new(w, h) else { return };
        c_fill(&c, w, h, th.field);
        if selected {
            let mut c2 = c;
            c2.rr(3.0 * k, 1.0 * k, w as f32 - 6.0 * k, h as f32 - 2.0 * k, 6.0 * k, Fill::Solid(th.sel), None);
            row_content(st, &c2, id, dis.itemID, &text, w, h, true);
            let _ = BitBlt(dis.hDC, r.left, r.top, w, h, Some(c2.dc), 0, 0, SRCCOPY);
        } else {
            row_content(st, &c, id, dis.itemID, &text, w, h, false);
            let _ = BitBlt(dis.hDC, r.left, r.top, w, h, Some(c.dc), 0, 0, SRCCOPY);
        }
        let _ = k;
    });
}

unsafe fn c_fill(c: &Canvas, w: i32, h: i32, col: Rgb) {
    let br = CreateSolidBrush(cref(col));
    FillRect(c.dc, &RECT { left: 0, top: 0, right: w, bottom: h }, br);
    let _ = DeleteObject(br.into());
    let _ = GdiFlush();
}

/// Logo (Record list, unless "Name only") and name, left-padded.
#[allow(clippy::too_many_arguments)]
unsafe fn row_content(st: &State, c: &Canvas, id: i32, item: u32, text: &str, w: i32, h: i32, sel: bool) {
    let (th, k) = (st.th, st.k);
    let mut x = (12.0 * k) as i32;
    if id == ID_TARGET && item != u32::MAX {
        let icon = st.target_icons.get(item as usize).copied().unwrap_or_default();
        if !icon.is_invalid() && st.view != 1 {
            let sz = (h - (8.0 * k) as i32).clamp(8, (22.0 * k) as i32);
            let _ = DrawIconEx(c.dc, x, (h - sz) / 2, icon, sz, sz, 0, None, DI_NORMAL);
            if st.view == 2 {
                return; // icon only (rows without an icon, like monitors, keep their name)
            }
            x += sz + (9.0 * k) as i32;
        }
    }
    let col = if sel && th.light { th.accent_text } else { th.text };
    c.text(st.fonts.body, col, RECT { left: x, top: 0, right: w - (6.0 * k) as i32, bottom: h }, text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
}

/// Original COMBOBOX window procedure (the same for every combo).
static COMBO_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Combos paint their closed box themselves: a rounded field in the look's
/// colours, the chosen item, and a small arrow. Everything else is the stock combo.
unsafe extern "system" fn combo_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let orig: WNDPROC = std::mem::transmute::<isize, WNDPROC>(COMBO_PROC.load(std::sync::atomic::Ordering::Relaxed));
    match msg {
        WM_PAINT => {
            combo_paint(h);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        _ => {}
    }
    let r = CallWindowProcW(orig, h, msg, wp, lp);
    if matches!(msg, WM_SETFOCUS | WM_KILLFOCUS | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_KEYDOWN | WM_CAPTURECHANGED | WM_ENABLE | CB_SETCURSEL | CB_SHOWDROPDOWN) {
        let _ = InvalidateRect(Some(h), None, false);
    }
    r
}

unsafe fn combo_paint(h: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(h, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    let (w, hh) = (rc.right, rc.bottom);
    let id = GetDlgCtrlID(h);
    let hot = GetFocus() == h || send(h, CB_GETDROPPEDSTATE, 0, 0) != 0;
    let i = send(h, CB_GETCURSEL, 0, 0);
    let text = if i >= 0 { combo_text(h, i) } else { String::new() };
    with_st(|st| {
        let (th, k) = (st.th, st.k);
        let Some(mut c) = patch(st, h, w, hh) else { return };
        let (wf, hf) = (w as f32, hh as f32);
        let one = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
        let full = RECT { left: 0, top: 0, right: w, bottom: hh };
        let ks = |v: f32| (v * k) as i32;
        // Short value: "1440p" for the resolution, the name for Record.
        let short = || -> String {
            if id == ID_RES && i >= 0 {
                return match st.res.get(i as usize) {
                    Some(0) => "Native".into(),
                    Some(v) => format!("{v}p"),
                    None => text.clone(),
                };
            }
            if id == ID_TARGET {
                return split_target(&text).0;
            }
            if id == ID_PRESET {
                return text.split(" - ").next().unwrap_or(&text).trim_end_matches(" Quality").to_string();
            }
            if id == ID_CODEC {
                return text.split(" (").next().unwrap_or(&text).to_string();
            }
            text.clone()
        };
        match sty_of(st, id) {
            Some(Sty::Row(label)) => {
                c.rr(0.0, hf - 1.0, wf, 1.0, 0.0, Fill::Solid(th.card_edge), None);
                c.text(st.fonts.body, th.text, full, &label, one);
                let lw = c.text_width(st.fonts.body, &label) + ks(16.0);
                c.text(st.fonts.icon_small, if hot { th.accent_text } else { th.muted }, full, G_RIGHT, one | DT_RIGHT);
                c.text(st.fonts.bold, if hot { th.accent_text } else { th.text }, RECT { left: lw, right: w - ks(20.0), ..full }, &short(), one | DT_RIGHT);
            }
            Some(Sty::Source(label, g)) => {
                c.text(st.fonts.icon, if hot { th.accent_text } else { th.text }, RECT { right: ks(26.0), ..full }, &g.to_string(), one | DT_CENTER);
                let mid = hh / 2;
                c.text(st.fonts.bold, th.text, RECT { left: ks(38.0), top: 0, right: w - ks(22.0), bottom: mid + ks(1.0) }, &label, DT_SINGLELINE | DT_BOTTOM | DT_END_ELLIPSIS);
                let sub = if text == "None" || text.is_empty() { "Not used".to_string() } else { text.clone() };
                c.text(st.fonts.small, if hot { th.accent_text } else { th.muted }, RECT { left: ks(38.0), top: mid + ks(2.0), right: w - ks(22.0), bottom: hh }, &sub, DT_SINGLELINE | DT_TOP | DT_END_ELLIPSIS);
                c.text(st.fonts.icon_small, th.muted, full, G_DOWN, one | DT_RIGHT);
            }
            other => {
                c.rr(0.5, 0.5, wf - 1.0, hf - 1.0, th.small_radius * 0.8 * k, Fill::Solid(th.field), Some(if hot { th.accent } else { th.field_edge }));
                let arrow = ks(26.0);
                let shown = if other == Some(Sty::Short) { short() } else { text.clone() };
                row_content(st, &c, id, if i >= 0 { i as u32 } else { u32::MAX }, &shown, w - arrow, hh, false);
                c.text(st.fonts.icon_small, th.muted, RECT { right: w - ks(10.0), ..full }, G_DOWN, one | DT_RIGHT);
            }
        }
        let _ = BitBlt(hdc, 0, 0, w, hh, Some(c.dc), 0, 0, SRCCOPY);
    });
    let _ = EndPaint(h, &ps);
}

unsafe fn browse(h: HWND) {
    let start = get_text(item(h, ID_FOLDER));
    if let Some(s) = pick_folder(Some(h), "Save clips to", &start) {
        set_text(item(h, ID_FOLDER), &s);
    }
}

/// Windows' folder picker, opened at `start` when it exists. None = cancelled.
pub(crate) unsafe fn pick_folder(owner: Option<HWND>, title: &str, start: &str) -> Option<String> {
    let d = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
    if let Ok(o) = d.GetOptions() {
        let _ = d.SetOptions(o | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
    }
    let t = wide(title);
    let _ = d.SetTitle(PCWSTR(t.as_ptr()));
    let ok = wide("Save clips here");
    let _ = d.SetOkButtonLabel(PCWSTR(ok.as_ptr()));
    // Open at the folder, or its nearest parent that exists (Videos\LeanClip isn't made yet on first start).
    let start = std::path::Path::new(start).ancestors().find(|a| a.is_dir()).map(|a| a.display().to_string()).unwrap_or_default();
    let sw = wide(&start);
    if let Ok(f) = windows::Win32::UI::Shell::SHCreateItemFromParsingName::<_, _, windows::Win32::UI::Shell::IShellItem>(PCWSTR(sw.as_ptr()), None) {
        let _ = d.SetFolder(&f);
    }
    d.Show(owner).ok()?;
    let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as _));
    (!s.is_empty()).then_some(s)
}

unsafe fn collect(h: HWND) -> Option<(HWND, Config)> {
    let (height, fps, mbps) = quality(h);
    let num = |id: i32, d: u32| get_text(item(h, id)).trim().parse::<u32>().unwrap_or(d);
    let sel = |id: i32| combo_sel(item(h, id));
    let (target_i, desk_i, mic1_i, mic2_i) = (sel(ID_TARGET), sel(ID_DESK), sel(ID_MIC1), sel(ID_MIC2));
    let (desk2_i, view_i) = (sel(ID_DESK2), sel(ID_VIEW));
    let strength = send(item(h, ID_DENOISE_LVL), TBM_GETPOS, 0, 0).clamp(0, 100) as u32;
    let d2v = num(ID_DESK2VOL, 100);
    let games = get_text(item(h, ID_GAMES)).trim().to_string();
    let hidden = get_text(item(h, ID_HIDDEN)).trim().to_string();
    let folder = get_text(item(h, ID_FOLDER)).trim().to_string();
    let t = TOGGLES.map(|id| toggled(h, id)); // only_games, hook, cursor, sound, autostart, 4 tracks
    let (gpu, hevc) = (sel(ID_ENCODER) == 0, sel(ID_CODEC) == 1);
    let (secs, dv, m1, m2) = (num(ID_SECS, 30), num(ID_DESKVOL, 100), num(ID_MIC1VOL, 100), num(ID_MIC2VOL, 100));
    with_st(|s| {
        let mut c = s.base.clone();
        c.target = s.targets.get(target_i).cloned().unwrap_or_else(|| "auto".into());
        c.only_games = t[0];
        c.games = games;
        c.hidden_games = hidden;
        c.height = height;
        c.fps = fps;
        c.mbps = mbps;
        c.preset = PRESETS.get(preset_index(height, fps, mbps)).map(|p| p.0).unwrap_or("custom").to_string();
        c.gpu = gpu;
        c.hevc = hevc;
        c.seconds = secs.clamp(5, 600);
        c.desktop_audio = s.desk.get(desk_i).cloned().unwrap_or_default();
        c.desktop_audio2 = s.desk.get(desk2_i).cloned().unwrap_or_default();
        c.desktop2_vol = d2v.min(400);
        c.denoise_strength = strength;
        c.target_view = (view_i as u32).min(2);
        c.mic1 = s.mic.get(mic1_i).cloned().unwrap_or_default();
        c.mic2 = s.mic.get(mic2_i).cloned().unwrap_or_default();
        c.desktop_vol = dv.min(400);
        c.mic1_vol = m1.min(400);
        c.mic2_vol = m2.min(400);
        if s.hk_vk != 0 {
            c.hk_vk = s.hk_vk;
            c.hk_mods = s.hk_mods;
        }
        c.hook = t[1];
        if !folder.is_empty() {
            c.folder = folder;
        }
        c.cursor = t[2];
        c.sound = t[3];
        c.autostart = t[4];
        c.track_game = t[5];
        c.track_apps = t[6];
        c.track_mic = t[7];
        c.set_exclude("spotify.exe", t[8]);
        c.noise_suppress = t[9];
        c.phone = t[10];
        c.sanitize();
        (s.tray, c)
    })
}

/// The 25-200% menu under a % button; picking one sets that source's volume.
unsafe fn vol_presets(h: HWND, id: i32, i: usize) {
    let (sid, eid) = VOLS[i];
    let cur: u32 = get_text(item(h, eid)).trim().parse().unwrap_or(100);
    let m = CreatePopupMenu().unwrap_or_default();
    for (n, v) in VOL_PRESETS.iter().enumerate() {
        let t = wide(&format!("{v}%"));
        let f = if *v == cur { MF_STRING | MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(m, f, n + 1, PCWSTR(t.as_ptr()));
    }
    let mut r = RECT::default();
    let _ = GetWindowRect(item(h, id), &mut r);
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, r.left, r.bottom, None, h, None).0;
    let _ = DestroyMenu(m);
    let Some(&v) = (cmd as usize).checked_sub(1).and_then(|n| VOL_PRESETS.get(n)) else { return };
    set_text(item(h, eid), &v.to_string());
    with_st(|st| st.vol_text[i] = v.to_string());
    let tb = item(h, sid);
    if !tb.is_invalid() {
        let vert = is_vertical(tb);
        send(tb, TBM_SETPOS, 1, if vert { 200 - v } else { v } as isize);
        // Same path as a drag: % label, hidden box and button follow.
        send(h, if vert { WM_VSCROLL } else { WM_HSCROLL }, 5, tb.0 as isize);
    }
    let _ = InvalidateRect(Some(item(h, id)), None, false);
}

unsafe fn on_command(h: HWND, id: i32, code: u32) {
    if code == CBN_DROPDOWN || code == CBN_CLOSEUP {
        let _ = InvalidateRect(Some(item(h, id)), None, false); // accent edge while open
    }
    if id >= 200 && code == BN_CLICKED {
        if let Some(Some(Sty::VolMenu(i))) = with_st(|s| sty_of(s, id)) {
            vol_presets(h, id, i);
            return;
        }
    }
    if id >= 200 {
        // Segmented parts and cards: pick that item of their combo.
        if let Some(Some(Sty::Seg(cb, i) | Sty::Pick(cb, i))) = with_st(|s| sty_of(s, id)) {
            if code == BN_CLICKED && (i as isize) < send(item(h, cb), CB_GETCOUNT, 0, 0) {
                send(item(h, cb), CB_SETCURSEL, i, 0);
                on_command(h, cb, CBN_SELCHANGE);
            }
        }
        return;
    }
    if TOGGLES.contains(&id) {
        if code == BN_CLICKED || code == BN_DOUBLECLICKED {
            let c = item(h, id);
            let on = GetWindowLongPtrW(c, GWLP_USERDATA) != 0;
            SetWindowLongPtrW(c, GWLP_USERDATA, (!on) as isize);
            let _ = InvalidateRect(Some(c), None, false);
            if id == ID_PHONE {
                let _ = PostMessageW(Some(h), WM_SWITCH_LOOK, WPARAM(1), LPARAM(0)); // show or hide the link
            }
        }
        return;
    }
    match id {
        ID_OK => {
            if let Some((tray, c)) = collect(h) {
                c.save();
                let b = Box::into_raw(Box::new(c));
                let _ = PostMessageW(Some(tray), crate::WM_APP_APPLY, WPARAM(0), LPARAM(b as isize));
            }
            let _ = DestroyWindow(h);
        }
        ID_CANCEL => {
            let _ = DestroyWindow(h);
        }
        ID_REFRESH => {
            fill_targets(h);
            let tiles = with_st(|s| s.styles.iter().filter(|x| matches!(x.1, Sty::Pick(ID_TARGET, _))).count()).unwrap_or(0);
            let n = send(item(h, ID_TARGET), CB_GETCOUNT, 0, 0).max(0) as usize;
            if tiles > 0 && n > tiles {
                // Same rebuild as a look change: unsaved edits are kept.
                let _ = PostMessageW(Some(h), WM_SWITCH_LOOK, WPARAM(1), LPARAM(0));
            } else {
                redraw_all(h);
            }
        }
        150..=153 => show_page(h, (id - NAVS[0]) as u8),
        ID_CHANGEKEY => {
            let _ = SetFocus(Some(item(h, ID_HOTKEY)));
        }
        // Reopen after the combo is done with this notification.
        ID_THEME if code == 1 /* CBN_SELCHANGE */ => {
            let _ = PostMessageW(Some(h), WM_SWITCH_LOOK, WPARAM(0), LPARAM(0));
        }
        ID_VIEW if code == CBN_SELCHANGE => {
            let v = combo_sel(item(h, ID_VIEW)).min(2) as u32;
            with_st(|s| s.view = v);
            let _ = InvalidateRect(Some(item(h, ID_TARGET)), None, true);
        }
        ID_CLIPS => {
            if let Some(tray) = with_st(|s| s.tray) {
                crate::open_clips(tray);
            }
        }
        ID_BROWSE => browse(h),
        ID_SHORTCUT => {
            let note = match crate::create_shortcut() {
                Ok(p) => (format!("\u{2713}  Shortcut created: {}", p.display()), true),
                Err(e) => (format!("Could not create the shortcut: {}", e.message()), false),
            };
            with_st(|st| {
                st.note = note;
                render(st);
            });
            let _ = InvalidateRect(Some(h), None, true);
        }
        ID_PRESET if code == CBN_SELCHANGE => {
            if let Some(p) = PRESETS.get(combo_sel(item(h, ID_PRESET))) {
                if let Some((res, fps, mbps)) = with_st(|s| (s.res.clone(), s.fps.clone(), s.mbps.clone())) {
                    select_value(h, ID_RES, &res, p.2);
                    select_value(h, ID_FPS, &fps, p.3);
                    select_value(h, ID_MBPS, &mbps, p.4);
                }
            }
            refresh(h);
        }
        ID_RES | ID_FPS | ID_MBPS | ID_ENCODER if code == CBN_SELCHANGE => refresh(h),
        ID_LENGTH if code == CBN_SELCHANGE => {
            if let Some(l) = LENGTHS.get(combo_sel(item(h, ID_LENGTH))) {
                set_text(item(h, ID_SECS), &l.0.to_string());
            } else {
                let _ = SetFocus(Some(item(h, ID_SECS)));
            }
            refresh(h);
        }
        ID_SECS if code == EN_CHANGE => {
            let secs: u32 = get_text(item(h, ID_SECS)).trim().parse().unwrap_or(0);
            send(item(h, ID_LENGTH), CB_SETCURSEL, LENGTHS.iter().position(|l| l.0 == secs).unwrap_or(LENGTHS.len()), 0);
            refresh(h);
        }
        _ => {}
    }
    if code == CBN_SELCHANGE {
        redraw_all(h);
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SWITCH_LOOK => {
            switch_theme(h, wp.0 == 1);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_RAM => {
            ram_tick(h);
            LRESULT(0)
        }
        WM_UPDATE => {
            let tag: Box<String> = Box::from_raw(lp.0 as *mut String);
            with_st(|st| {
                st.update = true;
                st.note = (format!("\u{2B07}  LeanClip {tag} is out: click here to download it"), true);
                render(st);
            });
            let _ = InvalidateRect(Some(h), None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            let hit = with_st(|st| {
                let r = st.note_rect.0;
                st.update && x >= r.left && x < r.right && y >= r.top && y < r.bottom
            })
            .unwrap_or(false);
            if hit {
                let u = wide(RELEASES);
                ShellExecuteW(None, w!("open"), PCWSTR(u.as_ptr()), None, None, SW_SHOWNORMAL);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            on_command(h, (wp.0 & 0xffff) as i32, ((wp.0 >> 16) & 0xffff) as u32);
            LRESULT(0)
        }
        WM_DRAWITEM => {
            draw_item(&*(lp.0 as *const DRAWITEMSTRUCT));
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(h, &mut ps);
            with_st(|st| {
                if let Some(c) = &st.canvas {
                    let r = ps.rcPaint;
                    let _ = BitBlt(hdc, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(c.dc), r.left, r.top, SRCCOPY);
                }
            });
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_HSCROLL | WM_VSCROLL => {
            let tb = HWND(lp.0 as _);
            let id = GetDlgCtrlID(tb);
            if let Some(Some((li, eid))) = with_st(|st| st.vals.iter().find(|v| v.0 == id).map(|v| (v.1, v.2))) {
                let mut v = send(tb, TBM_GETPOS, 0, 0);
                if is_vertical(tb) {
                    v = 200 - v;
                }
                if eid != 0 {
                    set_text(item(h, eid), &v.to_string());
                }
                if let Some(i) = VOLS.iter().position(|x| x.0 == id) {
                    let b = with_st(|st| {
                        st.vol_text[i] = v.to_string();
                        st.styles.iter().find(|x| x.1 == Sty::VolMenu(i)).map(|x| x.0)
                    })
                    .flatten();
                    if let Some(b) = b {
                        let _ = InvalidateRect(Some(item(h, b)), None, false);
                    }
                }
                let r = with_st(|st| {
                    let r = st.labels.get_mut(li).map(|l| {
                        l.text = format!("{v}%");
                        l.r
                    });
                    render(st);
                    r
                })
                .flatten();
                let _ = InvalidateRect(Some(h), r.as_ref().map(|r| r as *const RECT), false);
            }
            LRESULT(0)
        }
        WM_NOTIFY if is_slider((*(lp.0 as *const NMHDR)).idFrom as i32) && (*(lp.0 as *const NMHDR)).code == NM_CUSTOMDRAW => {
            LRESULT(slider_draw(&*(lp.0 as *const NMCUSTOMDRAW)))
        }
        WM_CTLCOLORSTATIC if is_slider(GetDlgCtrlID(HWND(lp.0 as _))) => {
            let id = GetDlgCtrlID(HWND(lp.0 as _));
            LRESULT(with_st(|st| if slider_bg(st, id) == st.th.raised && st.th.paged() { st.panel_brush.0 } else { st.card_brush.0 } as isize).unwrap_or(0))
        }
        // Arcade's big seconds number sits straight on its card.
        WM_CTLCOLOREDIT if GetDlgCtrlID(HWND(lp.0 as _)) == ID_SECS && with_st(|st| st.th.arcade()).unwrap_or(false) => {
            let hdc = HDC(wp.0 as _);
            let th = with_st(|st| st.th).unwrap_or(ARCADE);
            SetTextColor(hdc, cref(th.text));
            SetBkColor(hdc, cref(th.card));
            LRESULT(with_st(|st| st.card_brush.0 as isize).unwrap_or(0))
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC => {
            let hdc = HDC(wp.0 as _);
            let th = with_st(|st| st.th).unwrap_or(MIDNIGHT);
            SetTextColor(hdc, cref(th.text));
            SetBkColor(hdc, cref(th.field));
            LRESULT(with_st(|st| st.field_brush.0 as isize).unwrap_or(0))
        }
        WM_CLOSE => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            let st = ST.with(|st| st.borrow_mut().take());
            if let Some(s) = st {
                if s.capturing {
                    crate::set_hotkey_capture(false);
                }
                drop(s.canvas);
                for f in [s.fonts.body, s.fonts.bold, s.fonts.title, s.fonts.small, s.fonts.brand, s.fonts.mono, s.fonts.small_bold, s.fonts.icon, s.fonts.icon_small, s.fonts.big, s.fonts.cap] {
                    let _ = DeleteObject(f.into());
                }
                let _ = DeleteObject(s.field_brush.into());
                let _ = DeleteObject(s.card_brush.into());
                let _ = DeleteObject(s.panel_brush.into());
                let _ = DestroyIcon(s.icon);
                for i in s.target_icons {
                    if !i.is_invalid() {
                        let _ = DestroyIcon(i);
                    }
                }
                // Trim RAM again a few seconds after the window closes.
                let _ = SetTimer(Some(s.tray), 2, 3000, None);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
