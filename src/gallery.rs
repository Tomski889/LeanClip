//! "Your clips" window: a grid of saved clips with thumbnails. Click a clip to
//! play it; right-click for Show in Explorer / Copy / Delete. Like the settings
//! window it only exists while open: thumbnails, fonts and the paint buffer
//! are all freed when it closes.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, CF_HDROP, DROPEFFECT_COPY};
use windows::Win32::UI::Controls::{SetScrollInfo, SetWindowTheme};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_F5};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SHDoDragDrop, BHID_DataObject, SHFileOperationW, ShellExecuteW, DROPFILES, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::Config;
use crate::ui::*;
use crate::util::wide;

const WM_THUMB: u32 = WM_APP + 20;
/// From the rename box: wparam 1 = keep the new name, 0 = cancel.
const WM_RENAME_END: u32 = WM_APP + 21;
static EDIT_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
const HEADER: i32 = 112; // 96-dpi px
const CARD_MIN_W: i32 = 290;
const GAP: i32 = 16;
const SIDE: i32 = 24;
const MAX_CLIPS: usize = 300;

struct Thumb {
    px: Vec<u32>,
    w: i32,
    h: i32,
}

struct Clip {
    path: PathBuf,
    /// Logo cache key: the game's exe name without ".exe" (start of the file name).
    game: String,
    title: String,
    when: String,
    secs: Option<f64>,
    bytes: u64,
    thumb: Option<Thumb>,
    thumb_failed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Hover {
    None,
    Card(usize),
    Btn(usize),
}

struct State {
    hwnd: HWND,
    tray: HWND,
    k: f32,
    folder: String,
    hotkey: String,
    clips: Vec<Clip>,
    total_files: usize,
    canvas: Option<Canvas>,
    bg: Vec<u32>,
    icon: HICON,
    f_body: HFONT,
    f_bold: HFONT,
    f_title: HFONT,
    f_small: HFONT,
    scroll: i32,
    content_h: i32,
    cols: i32,
    card_w: i32,
    card_h: i32,
    thumb_h: i32,
    hover: Hover,
    tracking: bool,
    /// Left button went down on this card at (x, y): a click opens it, a drag carries the file out.
    press: Option<(usize, i32, i32)>,
    /// Rename box open over a card: the edit control, the clip, its background brush.
    rename: Option<(HWND, PathBuf, HBRUSH)>,
    gen: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    /// Game logos by cache key (48x48 premultiplied BGRA), loaded from disk while open.
    logos: std::collections::HashMap<String, Option<Vec<u32>>>,
}

/// Load the logo of every game in the list that isn't loaded yet.
fn load_logos(st: &mut State) {
    for c in &st.clips {
        if !st.logos.contains_key(&c.game) {
            st.logos.insert(c.game.clone(), crate::gameinfo::load(&c.game));
        }
    }
}

/// Draw a cached logo at `size` px (box-filtered down from 48 px).
fn blit_logo(cv: &mut Canvas, logo: &[u32], x0: i32, y0: i32, size: i32) {
    let (cw, ch) = (cv.w, cv.h);
    let px = cv.pixels();
    let n = crate::gameinfo::ICON;
    for y in y0.max(0)..(y0 + size).min(ch) {
        for x in x0.max(0)..(x0 + size).min(cw) {
            let (sx0, sx1) = ((x - x0) * n / size, ((x - x0 + 1) * n / size).max((x - x0) * n / size + 1));
            let (sy0, sy1) = ((y - y0) * n / size, ((y - y0 + 1) * n / size).max((y - y0) * n / size + 1));
            let (mut a, mut r, mut g, mut b, mut cnt) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in sy0..sy1.min(n) {
                for sx in sx0..sx1.min(n) {
                    let p = logo[(sy * n + sx) as usize];
                    a += p >> 24;
                    r += (p >> 16) & 255;
                    g += (p >> 8) & 255;
                    b += p & 255;
                    cnt += 1;
                }
            }
            if cnt == 0 || a == 0 {
                continue;
            }
            // Premultiplied source over the canvas.
            let (a, r, g, b) = (a as f32 / cnt as f32 / 255.0, r as f32 / cnt as f32, g as f32 / cnt as f32, b as f32 / cnt as f32);
            let i = (y * cw + x) as usize;
            let d = px[i];
            let mix = |s: f32, dc: u32| (s + dc as f32 * (1.0 - a)).min(255.0) as u32;
            px[i] = (mix(r, (d >> 16) & 255) << 16) | (mix(g, (d >> 8) & 255) << 8) | mix(b, d & 255);
        }
    }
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

// ------------------------------------------------------------------ files

/// Clip length from our MP4's mvhd box (the index is at the front of the file).
fn mp4_seconds(path: &Path) -> Option<f64> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut b = vec![0u8; 64 * 1024];
    let n = f.read(&mut b).ok()?;
    let b = &b[..n];
    let i = b.windows(4).position(|w| w == b"mvhd")?;
    let v = *b.get(i + 4)?;
    let rd32 = |o: usize| b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as u64);
    let rd64 = |o: usize| b.get(o..o + 8).map(|s| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]));
    let (scale, dur) = if v == 1 { (rd32(i + 24)?, rd64(i + 28)?) } else { (rd32(i + 16)?, rd32(i + 20)?) };
    (scale > 0).then(|| dur as f64 / scale as f64)
}

/// "echovr 2026-11-12 00-46-34" -> ("echovr", "12 Nov 2026, 00:46")
pub(crate) fn split_name(stem: &str) -> (String, String) {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = stem.rsplitn(3, ' ').collect();
    if parts.len() == 3 {
        let (time, date, game) = (parts[0], parts[1], parts[2]);
        let d: Vec<&str> = date.split('-').collect();
        let t: Vec<&str> = time.split('-').collect();
        if d.len() == 3 && t.len() == 3 && d.iter().chain(t.iter()).all(|s| s.chars().all(|c| c.is_ascii_digit())) {
            let m = d[1].parse::<usize>().ok().filter(|m| (1..=12).contains(m)).map(|m| MONTHS[m - 1]).unwrap_or("?");
            return (game.to_string(), format!("{} {} {}, {}:{}", d[2].trim_start_matches('0'), m, d[0], t[0], t[1]));
        }
    }
    (stem.to_string(), String::new())
}

fn scan(folder: &str) -> (Vec<Clip>, usize) {
    let mut files: Vec<(std::time::SystemTime, PathBuf, u64)> = std::fs::read_dir(folder)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let ok = p.extension().map(|x| x.eq_ignore_ascii_case("mp4")).unwrap_or(false);
                    let m = e.metadata().ok()?;
                    (ok && m.is_file()).then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), p, m.len()))
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let total = files.len();
    let clips = files
        .into_iter()
        .take(MAX_CLIPS)
        .map(|(_, path, bytes)| {
            let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let (game, when) = split_name(&stem);
            let title = crate::gameinfo::name(&game).unwrap_or_else(|| game.clone());
            Clip { secs: mp4_seconds(&path), path, game: crate::gameinfo::key(&game), title, when, bytes, thumb: None, thumb_failed: false }
        })
        .collect();
    (clips, total)
}

fn fmt_bytes(b: u64) -> String {
    let mb = b as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

fn fmt_secs(s: f64) -> String {
    let s = s.round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

// ------------------------------------------------------------------ thumbnails

/// Windows' own video thumbnail (the same one Explorer shows).
unsafe fn load_thumb(path: &Path, w: i32, h: i32) -> Option<Thumb> {
    let p = wide(&path.display().to_string());
    let f: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None).ok()?;
    let hb = f.GetImage(SIZE { cx: w, cy: h }, SIIGBF_THUMBNAILONLY).ok()?;
    let mut bm = BITMAP::default();
    GetObjectW(hb.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
    let (bw, bh) = (bm.bmWidth, bm.bmHeight);
    let mut out = None;
    if bw > 0 && bh > 0 {
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bw,
                biHeight: -bh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u32; (bw * bh) as usize];
        let dc = GetDC(None);
        let n = GetDIBits(dc, hb, 0, bh as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if n > 0 {
            out = Some(Thumb { px, w: bw, h: bh });
        }
    }
    let _ = DeleteObject(hb.into());
    out
}

fn start_thumbs(st: &State) {
    let todo: Vec<PathBuf> = st.clips.iter().filter(|c| c.thumb.is_none() && !c.thumb_failed).map(|c| c.path.clone()).collect();
    if todo.is_empty() {
        return;
    }
    let gen = st.gen.fetch_add(1, Ordering::Relaxed) + 1;
    let (g, stop, hwnd) = (st.gen.clone(), st.stop.clone(), st.hwnd.0 as isize);
    let (w, h) = (st.card_w, st.thumb_h);
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        for p in todo {
            if stop.load(Ordering::Relaxed) || g.load(Ordering::Relaxed) != gen {
                break;
            }
            let t = load_thumb(&p, w, h);
            let b = Box::into_raw(Box::new((p, t)));
            if PostMessageW(Some(HWND(hwnd as _)), WM_THUMB, WPARAM(gen as usize), LPARAM(b as isize)).is_err() {
                drop(Box::from_raw(b));
                break;
            }
        }
        CoUninitialize();
    });
}

// ------------------------------------------------------------------ layout & drawing

fn layout(st: &mut State, cw: i32) {
    let k = st.k;
    let s = |v: i32| (v as f32 * k).round() as i32;
    let avail = cw - 2 * s(SIDE);
    st.cols = ((avail + s(GAP)) / (s(CARD_MIN_W) + s(GAP))).max(1);
    st.card_w = (avail - (st.cols - 1) * s(GAP)) / st.cols;
    st.thumb_h = (st.card_w - s(16)) * 9 / 16;
    st.card_h = s(8) + st.thumb_h + s(62);
    let rows = (st.clips.len() as i32 + st.cols - 1) / st.cols;
    st.content_h = s(HEADER) + rows * (st.card_h + s(GAP)) + s(GAP);
}

/// Card rect in client coordinates (scroll applied).
fn card_rect(st: &State, i: usize) -> RECT {
    let k = st.k;
    let s = |v: i32| (v as f32 * k).round() as i32;
    let (col, row) = (i as i32 % st.cols, i as i32 / st.cols);
    let x = s(SIDE) + col * (st.card_w + s(GAP));
    let y = s(HEADER) + row * (st.card_h + s(GAP)) - st.scroll;
    RECT { left: x, top: y, right: x + st.card_w, bottom: y + st.card_h }
}

fn buttons(st: &State, cw: i32) -> [(RECT, &'static str); 2] {
    let k = st.k;
    let s = |v: i32| (v as f32 * k).round() as i32;
    let y = s(34);
    let b2 = RECT { left: cw - s(SIDE) - s(128), top: y, right: cw - s(SIDE), bottom: y + s(38) };
    let b1 = RECT { left: b2.left - s(10) - s(96), top: y, right: b2.left - s(10), bottom: y + s(38) };
    [(b1, "Refresh"), (b2, "Open folder")]
}

/// Copy a thumbnail into the canvas, cropped to fill the rect, with rounded corners.
fn blit_thumb(cv: &mut Canvas, t: &Thumb, x0: i32, y0: i32, w: i32, h: i32, r: f32) {
    let (cw, ch) = (cv.w, cv.h);
    let px = cv.pixels();
    let scale = (w as f32 / t.w as f32).max(h as f32 / t.h as f32);
    let ox = (t.w as f32 * scale - w as f32) / 2.0;
    let oy = (t.h as f32 * scale - h as f32) / 2.0;
    for y in y0.max(0)..(y0 + h).min(ch) {
        let sy = (((y - y0) as f32 + oy + 0.5) / scale) as i32;
        let sy = sy.clamp(0, t.h - 1);
        for x in x0.max(0)..(x0 + w).min(cw) {
            let cov = (0.5 - sd_rrect(x as f32 + 0.5, y as f32 + 0.5, x0 as f32, y0 as f32, w as f32, h as f32, r)).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let sx = ((((x - x0) as f32 + ox + 0.5) / scale) as i32).clamp(0, t.w - 1);
            let s = t.px[(sy * t.w + sx) as usize];
            let c = (((s >> 16) & 255) as f32, ((s >> 8) & 255) as f32, (s & 255) as f32);
            let i = (y * cw + x) as usize;
            px[i] = blend(px[i], c, cov);
        }
    }
}

fn play_badge(cv: &mut Canvas, cx: f32, cy: f32, r: f32) {
    let lk = theme();
    cv.rr(cx - r, cy - r, r * 2.0, r * 2.0, r, Fill::HGrad(lk.accent, lk.accent2), None);
    let tri = [(cx - r * 0.32, cy - r * 0.45), (cx + r * 0.5, cy), (cx - r * 0.32, cy + r * 0.45)];
    let (w, h) = (cv.w, cv.h);
    let px = cv.pixels();
    for y in ((cy - r) as i32).max(0)..((cy + r) as i32 + 1).min(h) {
        for x in ((cx - r) as i32).max(0)..((cx + r) as i32 + 1).min(w) {
            let a = (0.5 - sd_poly(x as f32 + 0.5, y as f32 + 0.5, &tri)).clamp(0.0, 1.0);
            if a > 0.0 {
                let i = (y * w + x) as usize;
                px[i] = blend(px[i], f3(lk.on_accent), a);
            }
        }
    }
}

unsafe fn render(st: &mut State) {
    let lk = theme();
    let k = st.k;
    let s = |v: i32| (v as f32 * k).round() as i32;
    let sf = |v: f32| v * k;
    let Some(mut canvas) = st.canvas.take() else { return };
    let cv = &mut canvas;
    let (cw, ch) = (cv.w, cv.h);
    let _ = GdiFlush();
    if st.bg.len() != (cw * ch) as usize {
        background(cv);
        st.bg = cv.pixels().to_vec();
    } else {
        cv.pixels().copy_from_slice(&st.bg);
    }
    let header = s(HEADER) - s(8);
    // Cards (pixels).
    let first_row = (st.scroll / (st.card_h + s(GAP))).max(0) as usize;
    let mut visible = Vec::new();
    for i in (first_row * st.cols as usize)..st.clips.len() {
        let r = card_rect(st, i);
        if r.top > ch {
            break;
        }
        if r.bottom < header {
            continue;
        }
        visible.push((i, r));
    }
    for &(i, r) in &visible {
        let hov = st.hover == Hover::Card(i);
        cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, sf(13.0), Fill::Solid(if hov { lk.raised } else { lk.card }), Some(if hov { lk.accent_text } else { lk.card_edge }));
        let (tx, ty, tw) = (r.left + s(8), r.top + s(8), r.right - r.left - s(16));
        let c = &st.clips[i];
        match &c.thumb {
            Some(t) => blit_thumb(cv, t, tx, ty, tw, st.thumb_h, sf(9.0)),
            None => cv.rr(tx as f32, ty as f32, tw as f32, st.thumb_h as f32, sf(9.0), Fill::Solid(lk.field), Some(lk.field_edge)),
        }
        if let Some(sec) = c.secs {
            let _ = sec;
            let bw = sf(48.0);
            cv.rr((tx + tw) as f32 - bw - sf(8.0), (ty + st.thumb_h) as f32 - sf(30.0), bw, sf(22.0), sf(7.0), Fill::Solid((8, 12, 16)), None);
        }
        if hov || c.thumb.is_none() {
            play_badge(cv, tx as f32 + tw as f32 / 2.0, ty as f32 + st.thumb_h as f32 / 2.0, sf(if hov { 26.0 } else { 20.0 }));
        }
        if let Some(Some(logo)) = st.logos.get(&c.game) {
            blit_logo(cv, logo, tx + s(2), ty + st.thumb_h + s(12), s(40));
        }
    }
    // Header band over scrolled cards.
    let hb = (header * cw) as usize;
    cv.pixels()[..hb].copy_from_slice(&st.bg[..hb]);
    let btns = buttons(st, cw);
    for (bi, (r, _)) in btns.iter().enumerate() {
        let hov = st.hover == Hover::Btn(bi);
        cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, sf(10.0), Fill::Solid(if hov { lk.raised } else { lk.btn }), Some(if hov { lk.accent_text } else { lk.btn_edge }));
    }
    // GDI text.
    let _ = DrawIconEx(cv.dc, s(28), s(26), st.icon, s(48), s(48), 0, None, DI_NORMAL);
    cv.text(st.f_title, lk.text, RECT { left: s(90), top: s(22), right: cw, bottom: s(56) }, "Your clips", DT_SINGLELINE);
    let total: u64 = st.clips.iter().map(|c| c.bytes).sum();
    let more = if st.total_files > st.clips.len() { format!(" (newest {} shown)", st.clips.len()) } else { String::new() };
    let sub = format!("{} clip{}{}  \u{00B7}  {}  \u{00B7}  {}  \u{00B7}  drag a clip onto Medal or Discord to import it", st.total_files, if st.total_files == 1 { "" } else { "s" }, more, fmt_bytes(total), st.folder);
    let sub_r = RECT { left: s(91), top: s(58), right: btns[0].0.left - s(16), bottom: s(80) };
    cv.text(st.f_body, lk.muted, sub_r, &sub, DT_SINGLELINE | DT_PATH_ELLIPSIS);
    for (r, label) in btns {
        cv.text(st.f_body, lk.accent_text, r, label, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    }
    let rgn = CreateRectRgn(0, header, cw, ch);
    SelectClipRgn(cv.dc, Some(rgn));
    for &(i, r) in &visible {
        let c = &st.clips[i];
        let (tx, ty, tw) = (r.left + s(8), r.top + s(8), r.right - r.left - s(16));
        if let Some(sec) = c.secs {
            let br = RECT { left: tx + tw - s(56), top: ty + st.thumb_h - s(30), right: tx + tw - s(8), bottom: ty + st.thumb_h - s(8) };
            cv.text(st.f_small, (255, 255, 255), br, &fmt_secs(sec), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        }
        if c.thumb.is_none() && c.thumb_failed {
            let nr = RECT { left: tx, top: ty + st.thumb_h / 2 + s(26), right: tx + tw, bottom: ty + st.thumb_h };
            cv.text(st.f_small, lk.muted, nr, "No preview", DT_SINGLELINE | DT_CENTER | DT_TOP);
        }
        let y = ty + st.thumb_h + s(10);
        let lx = tx + if matches!(st.logos.get(&c.game), Some(Some(_))) { s(52) } else { s(2) };
        cv.text(st.f_bold, lk.text, RECT { left: lx, top: y, right: tx + tw, bottom: y + s(22) }, &c.title, DT_SINGLELINE | DT_END_ELLIPSIS);
        let info = [c.when.clone(), fmt_bytes(c.bytes)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  \u{00B7}  ");
        cv.text(st.f_body, lk.muted, RECT { left: lx, top: y + s(24), right: tx + tw, bottom: y + s(46) }, &info, DT_SINGLELINE | DT_END_ELLIPSIS);
    }
    if st.clips.is_empty() {
        let r = RECT { left: 0, top: header + s(80), right: cw, bottom: header + s(140) };
        cv.text(st.f_bold, lk.text, r, "No clips yet", DT_SINGLELINE | DT_CENTER | DT_TOP);
        let r = RECT { left: 0, top: header + s(110), right: cw, bottom: header + s(160) };
        cv.text(st.f_body, lk.muted, r, &format!("Press {} in a game to save the last moments. They show up here.", st.hotkey), DT_SINGLELINE | DT_CENTER | DT_TOP);
    }
    SelectClipRgn(cv.dc, None);
    let _ = DeleteObject(rgn.into());
    st.canvas = Some(canvas);
}

unsafe fn redraw(h: HWND) {
    with_st(|st| render(st));
    let _ = InvalidateRect(Some(h), None, false);
}

unsafe fn update_scrollbar(st: &mut State, ch: i32) {
    st.scroll = st.scroll.clamp(0, (st.content_h - ch).max(0));
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: st.content_h - 1,
        nPage: ch as u32,
        nPos: st.scroll,
        nTrackPos: 0,
    };
    SetScrollInfo(st.hwnd, SB_VERT, &si, true);
}

unsafe fn resize(h: HWND) {
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    let (cw, ch) = (rc.right.max(1), rc.bottom.max(1));
    with_st(|st| {
        let old_w = st.card_w;
        layout(st, cw);
        if st.canvas.as_ref().map(|c| c.w != cw || c.h != ch).unwrap_or(true) {
            st.canvas = None; // free the old one first
            st.canvas = Canvas::new(cw, ch);
            st.bg.clear();
        }
        update_scrollbar(st, ch);
        if old_w != 0 && (st.card_w - old_w).abs() > old_w / 3 {
            // Much bigger cards: reload sharper thumbnails.
            for c in &mut st.clips {
                c.thumb = None;
                c.thumb_failed = false;
            }
            start_thumbs(st);
        }
        render(st);
    });
    let _ = InvalidateRect(Some(h), None, false);
}

/// Rescan the folder (also called by the tray after a clip is saved).
pub fn refresh() {
    let Some(h) = hwnd() else { return };
    with_st(|st| {
        let (mut clips, total) = scan(&st.folder);
        for c in &mut clips {
            if let Some(old) = st.clips.iter_mut().find(|o| o.path == c.path && o.bytes == c.bytes) {
                c.thumb = old.thumb.take();
                c.thumb_failed = old.thumb_failed;
            }
        }
        st.clips = clips;
        st.total_files = total;
        load_logos(st);
        if matches!(st.hover, Hover::Card(_)) {
            st.hover = Hover::None;
        }
        start_thumbs(st);
    });
    unsafe { resize(h) };
}

// ------------------------------------------------------------------ actions

fn hit(st: &State, x: i32, y: i32, cw: i32) -> Hover {
    for (i, (r, _)) in buttons(st, cw).iter().enumerate() {
        if x >= r.left && x < r.right && y >= r.top && y < r.bottom {
            return Hover::Btn(i);
        }
    }
    if y < (st.k * (HEADER - 8) as f32) as i32 {
        return Hover::None;
    }
    for i in 0..st.clips.len() {
        let r = card_rect(st, i);
        if r.top > y {
            break;
        }
        if x >= r.left && x < r.right && y >= r.top && y < r.bottom {
            return Hover::Card(i);
        }
    }
    Hover::None
}

unsafe fn play(path: &Path) {
    let p = wide(&path.display().to_string());
    ShellExecuteW(None, w!("open"), PCWSTR(p.as_ptr()), None, None, SW_SHOWNORMAL);
}

/// Put the file on the clipboard so it can be pasted into Discord, Explorer, etc.
unsafe fn copy_file(h: HWND, path: &Path) -> bool {
    let mut list: Vec<u16> = path.display().to_string().encode_utf16().collect();
    list.extend_from_slice(&[0, 0]);
    let head = std::mem::size_of::<DROPFILES>();
    let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, head + list.len() * 2) else { return false };
    let p = GlobalLock(mem) as *mut u8;
    if p.is_null() {
        return false;
    }
    let df = DROPFILES { pFiles: head as u32, pt: POINT::default(), fNC: false.into(), fWide: true.into() };
    std::ptr::write_unaligned(p as *mut DROPFILES, df);
    std::ptr::copy_nonoverlapping(list.as_ptr() as *const u8, p.add(head), list.len() * 2);
    let _ = GlobalUnlock(mem);
    if OpenClipboard(Some(h)).is_err() {
        return false;
    }
    let _ = EmptyClipboard();
    let ok = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(mem.0))).is_ok();
    let _ = CloseClipboard();
    ok
}

unsafe fn delete(h: HWND, path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let q = wide(&format!("Move \"{name}\" to the Recycle Bin?"));
    if MessageBoxW(Some(h), PCWSTR(q.as_ptr()), w!("Delete clip"), MB_YESNO | MB_ICONQUESTION) != IDYES {
        return;
    }
    let mut from: Vec<u16> = path.display().to_string().encode_utf16().collect();
    from.extend_from_slice(&[0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: h,
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let _ = SHFileOperationW(&mut op);
    refresh();
}

unsafe fn context_menu(h: HWND, i: usize, x: i32, y: i32) {
    let Some(path) = with_st(|st| st.clips.get(i).map(|c| c.path.clone())).flatten() else { return };
    let m = CreatePopupMenu().unwrap_or_default();
    let _ = AppendMenuW(m, MF_STRING, 1, w!("Open"));
    let _ = AppendMenuW(m, MF_STRING, 5, w!("Open in Windows player"));
    let _ = AppendMenuW(m, MF_STRING, 2, w!("Show in Explorer"));
    let _ = AppendMenuW(m, MF_STRING, 3, w!("Copy (paste into Discord or a folder)"));
    let _ = AppendMenuW(m, MF_STRING, 6, w!("Rename"));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, MF_STRING, 4, w!("Delete..."));
    let mut pt = POINT { x, y };
    let _ = ClientToScreen(h, &mut pt);
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, h, None).0;
    let _ = DestroyMenu(m);
    match cmd {
        1 => crate::viewer::open(with_st(|st| st.tray).unwrap_or_default(), &path),
        5 => play(&path),
        2 => crate::open_path(&path.display().to_string(), true),
        3 => {
            copy_file(h, &path);
        }
        4 => delete(h, &path),
        6 => start_rename(h, i, &path),
        _ => {}
    }
}

/// A text box over the clip's name: Enter (or clicking away) renames the file, Esc cancels.
unsafe fn start_rename(h: HWND, i: usize, path: &Path) {
    end_rename(false);
    let Some((r, k, f)) = with_st(|st| (card_rect(st, i), st.k, st.f_bold)) else { return };
    let s = |v: i32| (v as f32 * k).round() as i32;
    let Some(thumb_h) = with_st(|st| st.thumb_h) else { return };
    let stem = path.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    let text = wide(&stem);
    let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let y = r.top + s(8) + thumb_h + s(8);
    let style = WINDOW_STYLE((WS_CHILD | WS_VISIBLE | WS_BORDER).0 | ES_AUTOHSCROLL as u32);
    let Ok(e) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), PCWSTR(text.as_ptr()), style, r.left + s(8), y, r.right - r.left - s(16), s(30), Some(h), None, Some(hinst), None) else { return };
    SendMessageW(e, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
    SendMessageW(e, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)), Some(LPARAM(-1)));
    let old = SetWindowLongPtrW(e, GWLP_WNDPROC, edit_proc as *const () as usize as isize);
    EDIT_PROC.store(old, Ordering::Relaxed);
    let brush = CreateSolidBrush(cref(theme().field));
    with_st(|st| st.rename = Some((e, path.to_path_buf(), brush)));
    let _ = SetFocus(Some(e));
}

unsafe fn end_rename(keep: bool) {
    let Some((e, path, brush)) = with_st(|st| st.rename.take()).flatten() else { return };
    let mut buf = [0u16; 512];
    let n = GetWindowTextW(e, &mut buf) as usize;
    let new = String::from_utf16_lossy(&buf[..n]);
    let parent = GetParent(e).unwrap_or_default();
    let _ = DestroyWindow(e);
    let _ = DeleteObject(brush.into());
    let old = path.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    if keep && !new.trim().is_empty() && new.trim() != old {
        if let Err(msg) = crate::util::rename_clip(&path, &new) {
            let m = wide(&msg);
            MessageBoxW(Some(parent), PCWSTR(m.as_ptr()), w!("Rename clip"), MB_OK | MB_ICONWARNING);
        }
        refresh();
    }
}

unsafe extern "system" fn edit_proc(e: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let end = |keep: usize| {
        let _ = PostMessageW(GetParent(e).ok(), WM_RENAME_END, WPARAM(keep), LPARAM(0));
    };
    match msg {
        WM_KEYDOWN if wp.0 == 0x0D => return { end(1); LRESULT(0) },
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => return { end(0); LRESULT(0) },
        WM_CHAR if wp.0 == 0x0D || wp.0 == 0x1B => return LRESULT(0), // no beep
        WM_KILLFOCUS => end(1),
        _ => {}
    }
    let orig: WNDPROC = std::mem::transmute::<isize, WNDPROC>(EDIT_PROC.load(Ordering::Relaxed));
    CallWindowProcW(orig, e, msg, wp, lp)
}

// ------------------------------------------------------------------ window

pub fn open(tray: HWND, cfg: &Config) {
    let lk = theme();
    unsafe {
        if let Some(h) = hwnd() {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
            refresh();
            return;
        }
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("LeanClipGallery");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: crate::app_icon(32),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem();
        let k = dpi as f32 / 96.0;
        let style = WS_OVERLAPPEDWINDOW | WS_VSCROLL;
        let mut r = RECT { left: 0, top: 0, right: (1000.0 * k) as i32, bottom: (740.0 * k) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (ww, wh) = (ww.min(work.right - work.left), wh.min(work.bottom - work.top));
        let x = work.left + (work.right - work.left - ww) / 2;
        let y = work.top + (work.bottom - work.top - wh) / 2;
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("LeanClip - your clips"), style, x, y, ww, wh, None, None, Some(hinst), None) else {
            return;
        };
        let dark: i32 = (!lk.light) as i32;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let cap = cref(lk.bg);
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &cap as *const _ as _, 4);
        let edge = cref(lk.card_edge);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &edge as *const _ as _, 4);
        if !lk.light {
            let _ = SetWindowTheme(h, w!("DarkMode_Explorer"), None); // dark scrollbar
        }

        let (clips, total) = scan(&cfg.folder);
        ST.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd: h,
                tray,
                k,
                folder: cfg.folder.clone(),
                hotkey: crate::hotkey_name(cfg.hk_mods, cfg.hk_vk),
                clips,
                total_files: total,
                canvas: None,
                bg: Vec::new(),
                icon: crate::app_icon((48.0 * k).round() as i32),
                f_body: font(14, 400, k),
                f_bold: font(15, 600, k),
                f_title: font(28, 700, k),
                f_small: font(12, 600, k),
                scroll: 0,
                content_h: 0,
                cols: 1,
                card_w: 0,
                card_h: 0,
                thumb_h: 0,
                hover: Hover::None,
                tracking: false,
                press: None,
                rename: None,
                gen: Arc::new(AtomicU32::new(0)),
                stop: Arc::new(AtomicBool::new(false)),
                logos: Default::default(),
            })
        });
        with_st(load_logos);
        resize(h);
        with_st(|st| start_thumbs(st));
        let _ = ShowWindow(h, SW_SHOWNORMAL);
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

unsafe fn client_size(h: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    (rc.right, rc.bottom)
}

unsafe fn scroll_to(h: HWND, pos: i32) {
    end_rename(false); // the box would no longer sit on its card
    let (_, ch) = client_size(h);
    let changed = with_st(|st| {
        let old = st.scroll;
        st.scroll = pos;
        update_scrollbar(st, ch);
        old != st.scroll
    })
    .unwrap_or(false);
    if changed {
        on_mouse(h, None);
        redraw(h);
    }
}

/// Update hover from the cursor (None = use the current cursor position).
/// Drag a clip file out to another app (Medal, Discord, Explorer). Copy only:
/// the clip always stays in LeanClip's folder.
unsafe fn drag_out(path: &Path) {
    let _ = OleInitialize(None);
    let w = wide(&path.display().to_string());
    if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None) {
        if let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) {
            let _ = SHDoDragDrop(None, &data, None, DROPEFFECT_COPY);
        }
    }
    OleUninitialize();
}

unsafe fn on_mouse(h: HWND, at: Option<(i32, i32)>) -> bool {
    let (x, y) = at.unwrap_or_else(|| {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = ScreenToClient(h, &mut p);
        (p.x, p.y)
    });
    let (cw, _) = client_size(h);
    with_st(|st| {
        let hv = hit(st, x, y, cw);
        let changed = hv != st.hover;
        st.hover = hv;
        if changed {
            render(st);
        }
        changed
    })
    .unwrap_or(false)
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let xy = || ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
    match msg {
        WM_SIZE => {
            resize(h);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mi = &mut *(lp.0 as *mut MINMAXINFO);
            let k = GetDpiForSystem() as f32 / 96.0;
            mi.ptMinTrackSize = POINT { x: (560.0 * k) as i32, y: (420.0 * k) as i32 };
            LRESULT(0)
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
        WM_RENAME_END => {
            end_rename(wp.0 == 1);
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wp.0 as _);
            let lk = theme();
            SetTextColor(hdc, cref(lk.text));
            SetBkColor(hdc, cref(lk.field));
            LRESULT(with_st(|st| st.rename.as_ref().map(|r| r.2 .0 as isize)).flatten().unwrap_or(0))
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy();
            let (cw, _) = client_size(h);
            with_st(|st| st.press = if let Hover::Card(i) = hit(st, x, y, cw) { Some((i, x, y)) } else { None });
            LRESULT(0)
        }
        WM_MOUSEMOVE if wp.0 & 1 != 0 => {
            // Dragging a card: once it has moved a few pixels, hand the file to Windows drag and drop.
            let (x, y) = xy();
            let (dx, dy) = (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG));
            let start = with_st(|st| match st.press {
                Some((i, px, py)) if (x - px).abs() > dx || (y - py).abs() > dy => {
                    st.press = None;
                    st.clips.get(i).map(|c| c.path.clone())
                }
                _ => None,
            })
            .flatten();
            if let Some(p) = start {
                drag_out(&p);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let need_track = with_st(|st| !std::mem::replace(&mut st.tracking, true)).unwrap_or(false);
            if need_track {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
            }
            if on_mouse(h, Some(xy())) {
                let _ = InvalidateRect(Some(h), None, false);
            }
            let hand = with_st(|st| st.hover != Hover::None).unwrap_or(false);
            let _ = SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => LRESULT(1),
        0x02A3 /* WM_MOUSELEAVE */ => {
            let changed = with_st(|st| {
                st.tracking = false;
                let c = st.hover != Hover::None;
                st.hover = Hover::None;
                if c {
                    render(st);
                }
                c
            })
            .unwrap_or(false);
            if changed {
                let _ = InvalidateRect(Some(h), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy();
            let (cw, _) = client_size(h);
            let target = with_st(|st| match (hit(st, x, y, cw), st.press.take()) {
                // A card opens only when the press started on it (not after a drag).
                (Hover::Card(i), Some((pi, _, _))) if pi == i => st.clips.get(i).map(|c| (0, c.path.clone())),
                (Hover::Card(_), _) => None,
                (Hover::Btn(b), _) => Some((b + 1, PathBuf::from(&st.folder))),
                (Hover::None, _) => None,
            })
            .flatten();
            match target {
                Some((0, p)) => crate::viewer::open(with_st(|st| st.tray).unwrap_or_default(), &p),
                Some((1, _)) => refresh(),
                Some((_, p)) => crate::open_path(&p.display().to_string(), false),
                None => {}
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = xy();
            let (cw, _) = client_size(h);
            if let Some(Hover::Card(i)) = with_st(|st| hit(st, x, y, cw)) {
                context_menu(h, i, x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
            if let Some((pos, k)) = with_st(|st| (st.scroll, st.k)) {
                scroll_to(h, pos - delta * (120.0 * k) as i32 / 120);
            }
            LRESULT(0)
        }
        WM_VSCROLL => {
            let (_, ch) = client_size(h);
            if let Some((pos, k)) = with_st(|st| (st.scroll, st.k)) {
                let line = (60.0 * k) as i32;
                let new = match (wp.0 & 0xffff) as i32 {
                    x if x == SB_LINEUP.0 => pos - line,
                    x if x == SB_LINEDOWN.0 => pos + line,
                    x if x == SB_PAGEUP.0 => pos - ch,
                    x if x == SB_PAGEDOWN.0 => pos + ch,
                    x if x == SB_THUMBTRACK.0 || x == SB_THUMBPOSITION.0 => {
                        let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..Default::default() };
                        let _ = GetScrollInfo(h, SB_VERT, &mut si);
                        si.nTrackPos
                    }
                    x if x == SB_TOP.0 => 0,
                    x if x == SB_BOTTOM.0 => i32::MAX / 2,
                    _ => pos,
                };
                scroll_to(h, new);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match wp.0 as u16 {
                x if x == VK_ESCAPE.0 => {
                    let _ = DestroyWindow(h);
                }
                x if x == VK_F5.0 => refresh(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_THUMB => {
            let b = Box::from_raw(lp.0 as *mut (PathBuf, Option<Thumb>));
            let (path, thumb) = *b;
            let gen = wp.0 as u32;
            let changed = with_st(|st| {
                if st.gen.load(Ordering::Relaxed) != gen {
                    return false;
                }
                if let Some(c) = st.clips.iter_mut().find(|c| c.path == path) {
                    c.thumb_failed = thumb.is_none();
                    c.thumb = thumb;
                    render(st);
                    return true;
                }
                false
            })
            .unwrap_or(false);
            if changed {
                let _ = InvalidateRect(Some(h), None, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            let st = ST.with(|s| s.borrow_mut().take());
            if let Some(s) = st {
                s.stop.store(true, Ordering::Relaxed);
                drop(s.canvas);
                for f in [s.f_body, s.f_bold, s.f_title, s.f_small] {
                    let _ = DeleteObject(f.into());
                }
                let _ = DestroyIcon(s.icon);
                let _ = SetTimer(Some(s.tray), 2, 3000, None);
            }
            // Thumbnails still in flight are freed when their message is dropped.
            let mut m = MSG::default();
            while PeekMessageW(&mut m, Some(h), WM_THUMB, WM_THUMB, PM_REMOVE).as_bool() {
                drop(Box::from_raw(m.lParam.0 as *mut (PathBuf, Option<Thumb>)));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

#[test]
fn drag_data_has_the_file() {
    use windows::Win32::System::Com::{FORMATETC, DVASPECT_CONTENT, TYMED_HGLOBAL};
    unsafe {
        let _ = OleInitialize(None);
        let exe = std::env::current_exe().unwrap();
        let w = wide(&exe.display().to_string());
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).unwrap();
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
        let fe = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        assert!(data.QueryGetData(&fe).is_ok(), "no file list (CF_HDROP) in the drag data");
        OleUninitialize();
    }
}
