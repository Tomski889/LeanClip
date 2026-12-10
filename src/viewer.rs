//! Clip viewer: plays a clip with its separate audio tracks switchable on and
//! off, and "Save copy" writes a new clip with only the switched-on tracks
//! mixed into one. The original file is never changed.
//!
//! Video: Windows' Media Engine drawing into a child window, muted.
//! Audio: our own thread decodes every audio track once, then mixes the
//! switched-on ones to the default output device, following the video clock.
//! Like the other windows, everything is freed when it closes.

use std::cell::RefCell;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{implement, w, Interface, Result, BSTR, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::aac::{Encoder, RATE};
use crate::mp4read;
use crate::ui::*;
use crate::util::wide;

const WM_ENGINE: u32 = WM_APP + 30;
const WM_AUDIO_READY: u32 = WM_APP + 31;
const WM_SAVED: u32 = WM_APP + 32;
const WM_VIDEO_CLICK: u32 = WM_APP + 33;
const TICK: usize = 1;

/// Shared with the audio thread.
struct Shared {
    on: Vec<AtomicBool>,
    /// (video time in s, when it was read, playing, seek generation)
    clock: Mutex<(f64, Instant, bool, u32)>,
    gen: AtomicU32,
    stop: AtomicBool,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Play,
    Seek,
    Row(usize),
    Save,
}

struct State {
    hwnd: HWND,
    tray: HWND,
    k: f32,
    path: PathBuf,
    title: String,
    video: HWND,
    engine: Option<IMFMediaEngine>,
    names: Vec<String>,
    shared: Arc<Shared>,
    audio: Option<JoinHandle<()>>,
    canvas: Option<Canvas>,
    bg: Vec<u32>,
    f_body: HFONT,
    f_bold: HFONT,
    f_title: HFONT,
    f_small: HFONT,
    duration: f64,
    time: f64,
    playing: bool,
    hover: Hit,
    dragging: bool,
    status: (String, bool), // (text, is error)
    saving: bool,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn hwnd() -> Option<HWND> {
    ST.with(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.hwnd)))
}

fn with_st<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Track names as shown. Older clips stored "Game" and raw exe names
/// ("Ovrserver_x64", "OculusDash"); `game` is the clip's game key ("echovr").
pub(crate) fn nice(name: &str, game: &str) -> String {
    match name {
        "" => "Audio".into(),
        "Game" => crate::gameinfo::name(game).unwrap_or_else(|| crate::gameinfo::display_name(game, None)),
        "OculusDash" => "Oculus Dash".into(),
        n => crate::gameinfo::known_name(&n.to_ascii_lowercase()).map(String::from).unwrap_or_else(|| n.into()),
    }
}

fn fmt_time(s: f64) -> String {
    let s = s.max(0.0).floor() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

// ------------------------------------------------------------------ media engine

#[implement(IMFMediaEngineNotify)]
struct Notify(isize);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _p1: usize, _p2: u32) -> Result<()> {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.0 as _)), WM_ENGINE, WPARAM(event as usize), LPARAM(0));
        }
        Ok(())
    }
}

unsafe fn make_engine(main: HWND, video: HWND, path: &Path) -> Result<IMFMediaEngine> {
    let fac: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
    let mut attr = None;
    MFCreateAttributes(&mut attr, 3)?;
    let attr = attr.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER))?;
    let notify: IMFMediaEngineNotify = Notify(main.0 as isize).into();
    attr.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
    attr.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, video.0 as u64)?;
    attr.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
    let eng = fac.CreateInstance(0, &attr)?;
    eng.SetMuted(true)?; // we play the audio ourselves
    eng.SetAutoPlay(true)?;
    eng.SetSource(&BSTR::from(path.display().to_string()))?;
    Ok(eng)
}

unsafe fn fit_video(st: &State) {
    if let Some(e) = &st.engine {
        if let Ok(ex) = e.cast::<IMFMediaEngineEx>() {
            let mut rc = RECT::default();
            let _ = GetClientRect(st.video, &mut rc);
            let border = MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 };
            let _ = ex.UpdateVideoStream(None, Some(&rc), Some(&border));
        }
    }
}

// ------------------------------------------------------------------ audio thread

fn want_format() -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: 3,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// Decode every audio track of the clip (48 kHz stereo i16, from clip time 0).
unsafe fn decode_all(path: &Path) -> std::result::Result<Vec<Vec<i16>>, String> {
    let tracks = mp4read::read(path).map_err(|e| e.to_string())?;
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for t in tracks.iter().filter(|t| !t.is_video) {
        out.push(mp4read::decode_track(&mut f, t).map_err(|e| format!("audio decode failed: {e}"))?);
    }
    Ok(out)
}

fn audio_thread(path: PathBuf, sh: Arc<Shared>, hwnd: isize) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        let r = decode_all(&path);
        let ok = r.is_ok();
        let msg = Box::into_raw(Box::new(r.as_ref().err().cloned().unwrap_or_default()));
        if PostMessageW(Some(HWND(hwnd as _)), WM_AUDIO_READY, WPARAM(ok as usize), LPARAM(msg as isize)).is_err() {
            drop(Box::from_raw(msg));
        }
        if let Ok(pcm) = r {
            if let Err(e) = play(&pcm, &sh) {
                crate::log!("viewer: audio output failed: {e}");
            }
        }
        let _ = MFShutdown();
        CoUninitialize();
    }
}

unsafe fn play(pcm: &[Vec<i16>], sh: &Shared) -> Result<()> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let want = want_format();
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 600_000, 0, &want.Format, None)?; // 60 ms
    let render: IAudioRenderClient = client.GetService()?;
    let size = client.GetBufferSize()?;
    client.Start()?;
    let mut pos: i64 = 0; // next frame to write, clip timeline
    let mut seen_gen = u32::MAX;
    let mut was_playing = false;
    let on: Vec<bool> = vec![false; pcm.len()];
    let mut on = on;
    while !sh.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(5));
        let pad = client.GetCurrentPadding()?;
        let n = size - pad;
        if n == 0 {
            continue;
        }
        let (t, at, playing, gen) = *sh.clock.lock().unwrap();
        let data = render.GetBuffer(n)? as *mut f32;
        if !playing {
            render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            was_playing = false;
            continue;
        }
        // Where the video is now, in frames; the frames written now are heard after `pad`.
        let now = ((t + at.elapsed().as_secs_f64()) * RATE as f64) as i64;
        let heard = pos - pad as i64;
        if gen != seen_gen || !was_playing || (heard - now).abs() > RATE as i64 * 8 / 100 {
            pos = now + pad as i64;
            seen_gen = gen;
        }
        was_playing = true;
        for (i, o) in on.iter_mut().enumerate() {
            *o = sh.on[i].load(Ordering::Relaxed);
        }
        let out = std::slice::from_raw_parts_mut(data, n as usize * 2);
        for f in 0..n as usize {
            let i = (pos + f as i64).max(0) as usize * 2;
            let (mut l, mut r) = (0i32, 0i32);
            for (ti, tr) in pcm.iter().enumerate() {
                if on[ti] && i + 1 < tr.len() {
                    l += tr[i] as i32;
                    r += tr[i + 1] as i32;
                }
            }
            out[f * 2] = (l as f32 / 32768.0).clamp(-1.0, 1.0);
            out[f * 2 + 1] = (r as f32 / 32768.0).clamp(-1.0, 1.0);
        }
        render.ReleaseBuffer(n, 0)?;
        pos += n as i64;
    }
    let _ = client.Stop();
    Ok(())
}

// ------------------------------------------------------------------ save copy

/// Unused file name next to the original: "<name> (Game, Discord).mp4".
fn copy_path(src: &Path, label: &str) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "clip".into());
    let dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
    for n in 1.. {
        let extra = if n == 1 { String::new() } else { format!(" {n}") };
        let p = dir.join(format!("{stem} ({label}){extra}.mp4"));
        if !p.exists() {
            return p;
        }
    }
    unreachable!()
}

/// Write a new clip: the same video, and one audio track mixing the tracks in `on`.
unsafe fn save_copy(src: &Path, on: &[bool], label: &str) -> std::result::Result<PathBuf, String> {
    let tracks = mp4read::read(src).map_err(|e| e.to_string())?;
    let video = tracks.iter().find(|t| t.is_video).ok_or("no video")?;
    let audio: Vec<&mp4read::Track> = tracks.iter().filter(|t| !t.is_video).collect();
    let mut f = File::open(src).map_err(|e| e.to_string())?;

    // Mix.
    let mut mix: Vec<i32> = Vec::new();
    for (i, t) in audio.iter().enumerate() {
        if !on.get(i).copied().unwrap_or(false) {
            continue;
        }
        let pcm = mp4read::decode_track(&mut f, t).map_err(|e| format!("audio decode failed: {e}"))?;
        if mix.len() < pcm.len() {
            mix.resize(pcm.len(), 0);
        }
        for (m, &v) in mix.iter_mut().zip(pcm.iter()) {
            *m += v as i32;
        }
    }
    // Encode.
    let mut frames: Vec<Vec<u8>> = Vec::new();
    if !mix.is_empty() {
        let pcm: Vec<i16> = mix.iter().map(|&v| v.clamp(-32768, 32767) as i16).collect();
        drop(mix);
        let enc = Encoder::new(24_000).map_err(|e| format!("AAC encoder failed: {e}"))?;
        let mut sink = |d: &[u8]| frames.push(d.to_vec());
        let chunk = 1024 * 2 * 8;
        for (ci, c) in pcm.chunks(chunk).enumerate() {
            let ts = (ci * chunk / 2) as i64 * 10_000_000 / RATE as i64;
            enc.feed(c, ts).map_err(|e| e.to_string())?;
            enc.drain(&mut sink).map_err(|e| e.to_string())?;
        }
        enc.finish(&mut sink).map_err(|e| e.to_string())?;
    }

    // Tracks for the muxer: the video copied as it is, plus the new mix.
    let vtrack = crate::mux::Track {
        is_video: true,
        name: "VideoHandler".into(),
        enabled: true,
        raw_stsd: Some(video.stsd.clone()),
        timescale: video.timescale,
        durations: video.durations.clone(),
        sizes: video.sizes.clone(),
        offsets: vec![],
        sync: video.sync.clone(),
        start_delay_ms: video.delay_ms,
    };
    let mut mtracks = vec![vtrack];
    if !frames.is_empty() {
        mtracks.push(crate::mux::audio_track(label, true, frames.iter().map(|f| f.len() as u32).collect(), 0));
    }
    // Interleave by time (100 ns units).
    let mut order: Vec<(i64, usize, usize)> = Vec::with_capacity(video.sizes.len() + frames.len());
    let mut t = video.delay_ms as i64 * 10_000;
    for (i, &d) in video.durations.iter().enumerate() {
        order.push((t, 0, i));
        t += d as i64 * 10_000_000 / video.timescale as i64;
    }
    for i in 0..frames.len() {
        order.push((i as i64 * 1024 * 10_000_000 / RATE as i64, 1, i));
    }
    order.sort_by_key(|&(t, k, i)| (t, k, i));
    let order: Vec<(usize, usize)> = order.into_iter().map(|(_, k, i)| (k, i)).collect();

    let info = crate::ring::VideoInfo { width: video.width, height: video.height, fps: 0, hevc: false, vps: vec![], sps: vec![], pps: vec![] };
    let dest = copy_path(src, label);
    let mut buf = Vec::new();
    let r = crate::mux::write_core(&dest, &info, mtracks, &order, &mut |ti, si, w| {
        if ti == 0 {
            mp4read::sample(&mut f, video, si, &mut buf)?;
            w.write_all(&buf)
        } else {
            w.write_all(&frames[si])
        }
    });
    if let Err(e) = r {
        let _ = std::fs::remove_file(&dest);
        return Err(e.to_string());
    }
    Ok(dest)
}

unsafe fn start_save(h: HWND) {
    let Some((src, on, label)) = with_st(|st| {
        if st.saving {
            return None;
        }
        let on: Vec<bool> = st.shared.on.iter().map(|a| a.load(Ordering::Relaxed)).collect();
        let picked: Vec<String> = st.names.iter().zip(&on).filter(|(_, &o)| o).map(|(n, _)| n.clone()).collect();
        let label = if picked.is_empty() { "no audio".to_string() } else { picked.join(", ") };
        st.saving = true;
        st.status = ("Saving a copy...".into(), false);
        Some((st.path.clone(), on, label))
    })
    .flatten() else { return };
    redraw(h);
    let hw = h.0 as isize;
    std::thread::spawn(move || {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        let r = save_copy(&src, &on, &label);
        let _ = MFShutdown();
        CoUninitialize();
        let (ok, text) = match r {
            Ok(p) => (true, format!("Saved {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())),
            Err(e) => (false, format!("Save copy failed: {e}")),
        };
        crate::log!("viewer: {text}");
        let b = Box::into_raw(Box::new(text));
        if PostMessageW(Some(HWND(hw as _)), WM_SAVED, WPARAM(ok as usize), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
    });
}

// ------------------------------------------------------------------ layout & drawing

struct Lay {
    video: RECT,
    play: RECT,
    seek: RECT,
    time: RECT,
    panel: RECT,
    rows: Vec<RECT>,
    save: RECT,
    status: RECT,
}

fn layout(st: &State, cw: i32, ch: i32) -> Lay {
    let s = |v: i32| (v as f32 * st.k).round() as i32;
    let m = s(20);
    let pw = s(300);
    let panel = RECT { left: cw - m - pw, top: s(84), right: cw - m, bottom: ch - m };
    let video = RECT { left: m, top: s(84), right: panel.left - s(16), bottom: ch - m - s(60) };
    let by = video.bottom + s(14);
    let play = RECT { left: m, top: by, right: m + s(44), bottom: by + s(44) };
    let time = RECT { left: video.right - s(110), top: by, right: video.right, bottom: by + s(44) };
    let seek = RECT { left: play.right + s(16), top: by + s(14), right: time.left - s(12), bottom: by + s(30) };
    let rows = (0..st.names.len()).map(|i| RECT { left: panel.left + s(10), top: panel.top + s(98) + i as i32 * s(42), right: panel.right - s(10), bottom: panel.top + s(98) + i as i32 * s(42) + s(36) }).collect();
    let save = RECT { left: panel.left + s(18), top: panel.bottom - s(18) - s(48), right: panel.right - s(18), bottom: panel.bottom - s(18) };
    let status = RECT { left: panel.left + s(18), top: save.top - s(64), right: panel.right - s(18), bottom: save.top - s(8) };
    Lay { video, play, seek, time, panel, rows, save, status }
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn hit(st: &State, l: &Lay, x: i32, y: i32) -> Hit {
    let pad = (6.0 * st.k) as i32;
    if inside(&l.play, x, y) {
        return Hit::Play;
    }
    if inside(&RECT { left: l.seek.left - pad, top: l.seek.top - pad * 2, right: l.seek.right + pad, bottom: l.seek.bottom + pad * 2 }, x, y) {
        return Hit::Seek;
    }
    for (i, r) in l.rows.iter().enumerate() {
        if inside(r, x, y) {
            return Hit::Row(i);
        }
    }
    if inside(&l.save, x, y) && !st.saving {
        return Hit::Save;
    }
    Hit::None
}

fn toggle(cv: &mut Canvas, x: f32, cy: f32, k: f32, on: bool) {
    let lk = theme();
    let (tw, th) = (36.0 * k, 20.0 * k);
    let ty = cy - th / 2.0;
    let knob = th - 6.0 * k;
    if on {
        cv.rr(x, ty, tw, th, th / 2.0, Fill::HGrad(lk.accent, lk.accent2), None);
        cv.rr(x + tw - 3.0 * k - knob, ty + 3.0 * k, knob, knob, knob, Fill::Solid((255, 255, 255)), None);
    } else {
        cv.rr(x, ty, tw, th, th / 2.0, Fill::Solid(lk.off), Some(lk.field_edge));
        cv.rr(x + 3.0 * k, ty + 3.0 * k, knob, knob, knob, Fill::Solid(lk.knob_off), None);
    }
}

fn tri(cv: &mut Canvas, pts: &[(f32, f32)], c: Rgb) {
    let (w, h) = (cv.w, cv.h);
    let x0 = pts.iter().map(|p| p.0).fold(f32::MAX, f32::min) as i32 - 1;
    let x1 = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max) as i32 + 2;
    let y0 = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min) as i32 - 1;
    let y1 = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max) as i32 + 2;
    let px = cv.pixels();
    for y in y0.max(0)..y1.min(h) {
        for x in x0.max(0)..x1.min(w) {
            let a = (0.5 - sd_poly(x as f32 + 0.5, y as f32 + 0.5, pts)).clamp(0.0, 1.0);
            if a > 0.0 {
                let i = (y * w + x) as usize;
                px[i] = blend(px[i], f3(c), a);
            }
        }
    }
}

unsafe fn render(st: &mut State) {
    let lk = theme();
    let k = st.k;
    let s = |v: f32| v * k;
    let si = |v: i32| (v as f32 * k).round() as i32;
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
    let l = layout(st, cw, ch);
    let rf = |r: &RECT| (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);

    // Play / pause.
    let (px, py, pw, _) = rf(&l.play);
    let (cx, cy, r) = (px + pw / 2.0, py + pw / 2.0, pw / 2.0);
    cv.rr(cx - r, cy - r, r * 2.0, r * 2.0, r, Fill::HGrad(lk.accent, lk.accent2), if st.hover == Hit::Play { Some(lk.text) } else { None });
    if st.playing {
        let (bw, bh) = (r * 0.22, r * 0.8);
        cv.rr(cx - r * 0.3, cy - bh / 2.0, bw, bh, s(2.0), Fill::Solid(lk.on_accent), None);
        cv.rr(cx + r * 0.08, cy - bh / 2.0, bw, bh, s(2.0), Fill::Solid(lk.on_accent), None);
    } else {
        tri(cv, &[(cx - r * 0.3, cy - r * 0.45), (cx + r * 0.5, cy), (cx - r * 0.3, cy + r * 0.45)], lk.on_accent);
    }
    // Seek bar.
    let (sx, sy, sw, sh) = rf(&l.seek);
    let frac = if st.duration > 0.0 { (st.time / st.duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let (bar_y, bar_h) = (sy + sh / 2.0 - s(3.0), s(6.0));
    cv.rr(sx, bar_y, sw, bar_h, s(3.0), Fill::Solid(lk.off), None);
    if frac > 0.0 {
        cv.rr(sx, bar_y, (sw * frac).max(bar_h), bar_h, s(3.0), Fill::HGrad(lk.accent, lk.accent2), None);
    }
    let kr = if st.hover == Hit::Seek || st.dragging { s(9.0) } else { s(7.0) };
    cv.rr(sx + sw * frac - kr, sy + sh / 2.0 - kr, kr * 2.0, kr * 2.0, kr, Fill::Solid(lk.accent), Some((255, 255, 255)));

    // Audio panel.
    let (ax, ay, aw, ah) = rf(&l.panel);
    cv.rr(ax, ay, aw, ah, s(13.0), Fill::Solid(lk.card), Some(lk.card_edge));
    let on: Vec<bool> = st.shared.on.iter().map(|a| a.load(Ordering::Relaxed)).collect();
    for (i, r) in l.rows.iter().enumerate() {
        let (rx, ry, rw, rh) = rf(r);
        if st.hover == Hit::Row(i) {
            cv.rr(rx, ry, rw, rh, s(8.0), Fill::Solid((26, 38, 48)), None);
        }
        toggle(cv, rx + s(8.0), ry + rh / 2.0, k, on[i]);
    }
    let (bx, by, bw, bh) = rf(&l.save);
    if st.saving {
        cv.rr(bx, by, bw, bh, s(10.0), Fill::Solid(lk.btn), Some(lk.btn_edge));
    } else {
        cv.rr(bx, by, bw, bh, s(10.0), Fill::HGrad(lk.accent, lk.accent2), if st.hover == Hit::Save { Some(lk.text) } else { None });
    }

    // Text.
    cv.text(st.f_title, lk.text, RECT { left: si(24), top: si(18), right: cw - si(24), bottom: si(52) }, &st.title, DT_SINGLELINE | DT_END_ELLIPSIS);
    let sub = st.path.display().to_string();
    cv.text(st.f_body, lk.muted, RECT { left: si(25), top: si(52), right: cw - si(24), bottom: si(74) }, &sub, DT_SINGLELINE | DT_PATH_ELLIPSIS);
    let tt = format!("{} / {}", fmt_time(st.time), fmt_time(st.duration));
    cv.text(st.f_body, lk.text, l.time, &tt, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
    cv.text(st.f_bold, lk.text, RECT { left: l.panel.left + si(18), top: l.panel.top + si(16), right: l.panel.right, bottom: l.panel.top + si(40) }, "Audio", DT_SINGLELINE);
    let help = if st.names.len() > 1 {
        "Switch off what you don't want to hear, like music. \"All audio\" is everything in one track, so it can't mute parts."
    } else {
        "This clip has one audio track. Newer clips get a track for the game and each app, so you can mute music."
    };
    cv.text(st.f_small, lk.muted, RECT { left: l.panel.left + si(18), top: l.panel.top + si(42), right: l.panel.right - si(18), bottom: l.panel.top + si(92) }, help, DT_WORDBREAK);
    for (i, r) in l.rows.iter().enumerate() {
        let tr = RECT { left: r.left + si(56), top: r.top, right: r.right, bottom: r.bottom };
        cv.text(st.f_body, if on[i] { lk.text } else { lk.muted }, tr, &st.names[i], DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    }
    cv.text(st.f_small, if st.status.1 { lk.warn } else { lk.accent_text }, l.status, &st.status.0, DT_WORDBREAK | DT_BOTTOM);
    let label = if st.saving { "Saving..." } else { "Save copy with these tracks" };
    cv.text(st.f_bold, if st.saving { lk.muted } else { lk.on_accent }, l.save, label, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    st.canvas = Some(canvas);
}

unsafe fn redraw(h: HWND) {
    with_st(|st| render(st));
    let _ = InvalidateRect(Some(h), None, false);
}

unsafe fn resize(h: HWND) {
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    let (cw, ch) = (rc.right.max(1), rc.bottom.max(1));
    with_st(|st| {
        if st.canvas.as_ref().map(|c| c.w != cw || c.h != ch).unwrap_or(true) {
            st.canvas = None;
            st.canvas = Canvas::new(cw, ch);
            st.bg.clear();
        }
        let l = layout(st, cw, ch);
        let v = l.video;
        let _ = SetWindowPos(st.video, None, v.left, v.top, (v.right - v.left).max(1), (v.bottom - v.top).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
        fit_video(st);
        render(st);
    });
    let _ = InvalidateRect(Some(h), None, false);
}

// ------------------------------------------------------------------ actions

/// Read the engine clock and pass it to the audio thread.
unsafe fn sync(st: &mut State, seeked: bool) {
    let Some(e) = &st.engine else { return };
    st.time = e.GetCurrentTime();
    let d = e.GetDuration();
    if d.is_finite() && d > 0.0 {
        st.duration = d;
    }
    st.playing = !e.IsPaused().as_bool() && !e.IsEnded().as_bool() && !e.IsSeeking().as_bool();
    if seeked {
        st.shared.gen.fetch_add(1, Ordering::Relaxed);
    }
    *st.shared.clock.lock().unwrap() = (st.time, Instant::now(), st.playing, st.shared.gen.load(Ordering::Relaxed));
}

unsafe fn toggle_play(h: HWND) {
    with_st(|st| {
        if let Some(e) = &st.engine {
            if e.IsEnded().as_bool() || (st.duration > 0.0 && st.time >= st.duration - 0.05) {
                let _ = e.SetCurrentTime(0.0);
                let _ = e.Play();
            } else if e.IsPaused().as_bool() {
                let _ = e.Play();
            } else {
                let _ = e.Pause();
            }
        }
        sync(st, true);
    });
    redraw(h);
}

unsafe fn seek_to(h: HWND, t: f64) {
    with_st(|st| {
        if let Some(e) = &st.engine {
            let t = t.clamp(0.0, (st.duration - 0.05).max(0.0));
            let _ = e.SetCurrentTime(t);
            st.time = t;
        }
        sync(st, true);
        st.time = st.engine.as_ref().map(|e| e.GetCurrentTime()).unwrap_or(st.time);
    });
    redraw(h);
}

unsafe fn seek_at_x(h: HWND, x: i32) {
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    let Some(t) = with_st(|st| {
        let l = layout(st, rc.right, rc.bottom);
        let f = (x - l.seek.left) as f64 / (l.seek.right - l.seek.left).max(1) as f64;
        f.clamp(0.0, 1.0) * st.duration
    }) else { return };
    seek_to(h, t);
}

unsafe fn click_row(h: HWND, i: usize) {
    with_st(|st| {
        let on = &st.shared.on;
        let now = !on[i].load(Ordering::Relaxed);
        on[i].store(now, Ordering::Relaxed);
        // "All audio" (track 0) already contains the other tracks: never play both.
        if now && st.names.len() > 1 {
            if i == 0 {
                for a in on.iter().skip(1) {
                    a.store(false, Ordering::Relaxed);
                }
            } else {
                on[0].store(false, Ordering::Relaxed);
            }
        }
    });
    redraw(h);
}

// ------------------------------------------------------------------ window

/// Open a clip in the viewer. `tray` may be null (standalone `--view`).
pub fn open(tray: HWND, path: &Path) {
    let lk = theme();
    unsafe {
        if let Some(h) = hwnd() {
            let _ = DestroyWindow(h);
        }
        let names: Vec<String> = match mp4read::read(path) {
            Ok(t) => t.iter().filter(|t| !t.is_video).map(|t| t.name.clone()).collect(),
            Err(e) => {
                let msg = wide(&format!("Can't open this clip:\n{e}"));
                MessageBoxW(None, PCWSTR(msg.as_ptr()), w!("LeanClip"), MB_OK | MB_ICONWARNING);
                if tray.0.is_null() {
                    PostQuitMessage(0);
                }
                return;
            }
        };
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("LeanClipViewer");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: crate::app_icon(32),
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(video_proc),
            hInstance: hinst,
            lpszClassName: w!("LeanClipVideo"),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        });
        let dpi = GetDpiForSystem();
        let k = dpi as f32 / 96.0;
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let mut r = RECT { left: 0, top: 0, right: (1180.0 * k) as i32, bottom: (720.0 * k) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (ww, wh) = ((r.right - r.left).min(work.right - work.left), (r.bottom - r.top).min(work.bottom - work.top));
        let x = work.left + (work.right - work.left - ww) / 2;
        let y = work.top + (work.bottom - work.top - wh) / 2;
        let file = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let title = wide(&format!("{file} - LeanClip"));
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), class, PCWSTR(title.as_ptr()), style, x, y, ww, wh, None, None, Some(hinst), None) else {
            return;
        };
        let dark: i32 = (!lk.light) as i32;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let cap = cref(lk.bg);
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &cap as *const _ as _, 4);
        let edge = cref(lk.card_edge);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &edge as *const _ as _, 4);
        let video = CreateWindowExW(WINDOW_EX_STYLE(0), w!("LeanClipVideo"), w!(""), WS_CHILD | WS_VISIBLE, 0, 0, 10, 10, Some(h), None, Some(hinst), None).unwrap_or_default();

        let shared = Arc::new(Shared {
            // With separate tracks, play those (each can be muted); else the one mix.
            on: names.iter().enumerate().map(|(i, _)| AtomicBool::new((i == 0) == (names.len() == 1))).collect(),
            clock: Mutex::new((0.0, Instant::now(), false, 0)),
            gen: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        });
        let (sh, p, hw) = (shared.clone(), path.to_path_buf(), h.0 as isize);
        let audio = std::thread::spawn(move || audio_thread(p, sh, hw));
        let (game, _) = crate::gallery::split_name(&file);
        ST.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd: h,
                tray,
                k,
                path: path.to_path_buf(),
                names: names.iter().map(|n| nice(n, &crate::gameinfo::key(&game))).collect(),
                title: crate::gameinfo::name(&game).unwrap_or(game),
                video,
                engine: None,
                shared,
                audio: Some(audio),
                canvas: None,
                bg: Vec::new(),
                f_body: font(14, 400, k),
                f_bold: font(16, 600, k),
                f_title: font(24, 700, k),
                f_small: font(13, 400, k),
                duration: 0.0,
                time: 0.0,
                playing: false,
                hover: Hit::None,
                dragging: false,
                status: ("Loading audio...".into(), false),
                saving: false,
            })
        });
        match make_engine(h, video, path) {
            Ok(e) => {
                with_st(|st| st.engine = Some(e));
            }
            Err(e) => {
                crate::log!("viewer: media engine failed: {e}");
                with_st(|st| st.status = (format!("Can't play the video: {e}"), true));
            }
        }
        resize(h);
        let _ = SetTimer(Some(h), TICK, 33, None);
        let _ = ShowWindow(h, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(h);
        let _ = SetFocus(Some(h));
    }
}

unsafe extern "system" fn video_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_LBUTTONUP {
        if let Ok(p) = GetParent(h) {
            let _ = PostMessageW(Some(p), WM_VIDEO_CLICK, WPARAM(0), LPARAM(0));
        }
        return LRESULT(0);
    }
    DefWindowProcW(h, msg, wp, lp)
}

unsafe fn client_hit(h: HWND, x: i32, y: i32) -> Hit {
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);
    with_st(|st| {
        let l = layout(st, rc.right, rc.bottom);
        hit(st, &l, x, y)
    })
    .unwrap_or(Hit::None)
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
            mi.ptMinTrackSize = POINT { x: (760.0 * k) as i32, y: (480.0 * k) as i32 };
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
        WM_TIMER if wp.0 == TICK => {
            let changed = with_st(|st| {
                let before = (st.time, st.playing, st.duration);
                sync(st, false);
                let c = before != (st.time, st.playing, st.duration);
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
        WM_ENGINE => {
            let ev = wp.0 as i32;
            if ev == MF_MEDIA_ENGINE_EVENT_ERROR.0 {
                with_st(|st| {
                    let code = st.engine.as_ref().and_then(|e| e.GetError().ok()).map(|e| e.GetErrorCode()).unwrap_or(0);
                    st.status = (format!("Can't play the video (error {code})."), true);
                });
                redraw(h);
            } else if ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 || ev == MF_MEDIA_ENGINE_EVENT_FORMATCHANGE.0 {
                with_st(|st| fit_video(st));
            }
            with_st(|st| sync(st, ev == MF_MEDIA_ENGINE_EVENT_SEEKED.0));
            LRESULT(0)
        }
        WM_AUDIO_READY => {
            let err = *Box::from_raw(lp.0 as *mut String);
            with_st(|st| {
                if !st.saving {
                    st.status = if wp.0 != 0 { (String::new(), false) } else { (format!("Can't play the audio: {err}"), true) };
                }
            });
            redraw(h);
            LRESULT(0)
        }
        WM_SAVED => {
            let text = *Box::from_raw(lp.0 as *mut String);
            with_st(|st| {
                st.saving = false;
                st.status = (text, wp.0 == 0);
            });
            redraw(h);
            crate::gallery::refresh();
            LRESULT(0)
        }
        WM_VIDEO_CLICK => {
            toggle_play(h);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy();
            if with_st(|st| st.dragging).unwrap_or(false) {
                seek_at_x(h, x);
                return LRESULT(0);
            }
            let hv = client_hit(h, x, y);
            let changed = with_st(|st| std::mem::replace(&mut st.hover, hv) != hv).unwrap_or(false);
            let _ = SetCursor(LoadCursorW(None, if hv != Hit::None { IDC_HAND } else { IDC_ARROW }).ok());
            if changed {
                redraw(h);
            }
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT && wp.0 == h.0 as usize => LRESULT(1),
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(h));
            let (x, y) = xy();
            if client_hit(h, x, y) == Hit::Seek {
                with_st(|st| st.dragging = true);
                SetCapture(h);
                seek_at_x(h, x);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy();
            if with_st(|st| std::mem::replace(&mut st.dragging, false)).unwrap_or(false) {
                let _ = ReleaseCapture();
                seek_at_x(h, x);
                redraw(h);
                return LRESULT(0);
            }
            match client_hit(h, x, y) {
                Hit::Play => toggle_play(h),
                Hit::Row(i) => click_row(h, i),
                Hit::Save => start_save(h),
                _ => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let step = |d: f64| {
                let t = with_st(|st| st.time).unwrap_or(0.0);
                seek_to(h, t + d);
            };
            match wp.0 as u16 {
                x if x == VK_ESCAPE.0 => {
                    let _ = DestroyWindow(h);
                }
                x if x == VK_SPACE.0 => toggle_play(h),
                x if x == VK_LEFT.0 => step(-5.0),
                x if x == VK_RIGHT.0 => step(5.0),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(h), TICK);
            let st = ST.with(|s| s.borrow_mut().take());
            if let Some(mut s) = st {
                s.shared.stop.store(true, Ordering::Relaxed);
                if let Some(e) = s.engine.take() {
                    let _ = e.Shutdown();
                }
                if let Some(t) = s.audio.take() {
                    let _ = t.join();
                }
                drop(s.canvas);
                for f in [s.f_body, s.f_bold, s.f_title, s.f_small] {
                    let _ = DeleteObject(f.into());
                }
                let _ = MFShutdown();
                if s.tray.0.is_null() {
                    PostQuitMessage(0);
                } else {
                    let _ = SetTimer(Some(s.tray), 2, 3000, None);
                }
            }
            // A save still running posts to a dead window; its text is dropped there.
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
