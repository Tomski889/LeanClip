//! Audio: WASAPI sources (desktop loopback, microphones, and per-program
//! "process loopback" for the game, Discord, Oculus Dash) mixed on one
//! 48 kHz clock and encoded to AAC-LC tracks:
//!   track 0 = the full mix (desktop audio + mics), what normal players play;
//!   tracks 1.. = one source each (Game, Discord, ...), so the clip viewer can
//!   mute them one by one.
//! Only encoded AAC frames go to the ring buffer; no raw PCM is kept.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{implement, Interface, Ref, Result, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, S_OK, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, GetCurrentProcessId, OpenProcess, SetEvent, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
    PROCESS_SYNCHRONIZE, TIMER_ALL_ACCESS,
};
use windows::Win32::System::Variant::VT_BLOB;

use crate::aac::{Encoder, RATE};
use crate::log;
use crate::ring::{Packet, Shared};
use crate::util::{from_wide, now_100ns};

const PRIME: usize = 960; // 20 ms jitter buffer before a source is mixed
const MAX_FIFO: usize = 4800; // cap a source's backlog at 100 ms
const LAG: i64 = 400_000; // mix 40 ms behind real time

pub enum Kind {
    /// "default" or an endpoint id. A loopback source with `exclude` names records
    /// all system sound except those programs (lower-case exe names) whenever one
    /// of them is running.
    Device { id: String, loopback: bool, exclude: Vec<String> },
    /// Everything a process (and its child processes) plays. With `exes` empty it
    /// is a fixed process (the game); otherwise it is an app found by the app
    /// scan (`exes[0]`, lower case), and `pid` is 0 while the app isn't playing.
    Process { exes: Vec<String>, pid: u32 },
}

pub struct SourceSpec {
    pub kind: Kind,
    pub volume: f32,
    pub label: String,
    /// RNNoise noise suppression (microphones): 0 = off, 1 = full; in between
    /// mixes in the raw mic.
    pub denoise: f32,
}

pub struct TrackSpec {
    pub name: String,
    /// Indexes into the source list.
    pub inputs: Vec<usize>,
    /// Encode from the start even while every input is silent (the full mix).
    /// Other tracks start the first time one of their inputs delivers sound.
    pub always: bool,
    pub bytes_per_sec: u32,
}

struct Src {
    spec: SourceSpec,
    open: Option<Open>,
    fifo: VecDeque<f32>, // stereo interleaved, 48 kHz
    primed: bool,
    /// Has delivered a non-silent sample (separate tracks wait for this).
    heard: bool,
    retry_at: i64,
    opened_id: String,
    ns: Option<Denoise>,
}

/// RNNoise (nnnoiseless) on 10 ms mono frames. Allocated only for a mic that is
/// actually recording; adds 10 ms of delay.
struct Denoise {
    st: Box<nnnoiseless::DenoiseState<'static>>,
    raw: VecDeque<f32>, // stereo interleaved, straight from the device
    inb: [f32; nnnoiseless::FRAME_SIZE],
    outb: [f32; nnnoiseless::FRAME_SIZE],
    /// The previous input frame: RNNoise's output lags its input by one frame,
    /// so this is the raw signal lined up with `outb`.
    dry: [f32; nnnoiseless::FRAME_SIZE],
    /// Share of the cleaned signal, 0..=1.
    wet: f32,
}

impl Denoise {
    fn new(wet: f32) -> Denoise {
        const N: usize = nnnoiseless::FRAME_SIZE;
        Denoise { st: nnnoiseless::DenoiseState::new(), raw: VecDeque::new(), inb: [0.0; N], outb: [0.0; N], dry: [0.0; N], wet: wet.clamp(0.0, 1.0) }
    }

    /// Clean every whole frame in `raw` into `fifo` (as stereo).
    fn run(&mut self, fifo: &mut VecDeque<f32>) {
        const N: usize = nnnoiseless::FRAME_SIZE;
        while self.raw.len() >= N * 2 {
            for i in 0..N {
                let (l, r) = (self.raw.pop_front().unwrap(), self.raw.pop_front().unwrap());
                self.inb[i] = (l + r) * 0.5 * 32767.0; // RNNoise works on 16-bit-scale samples
            }
            self.st.process_frame(&mut self.outb, &self.inb);
            for (&v, &d) in self.outb.iter().zip(&self.dry) {
                let v = ((v * self.wet + d * (1.0 - self.wet)) / 32767.0).clamp(-1.0, 1.0);
                fifo.push_back(v);
                fifo.push_back(v);
            }
            self.dry = self.inb;
        }
    }
}

struct Open {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    channels: usize,
    rate: u32,
    float: bool,
    bits: u16,
    // linear resampler state (only when rate != 48k)
    pos: f64,
    prev: [f32; 2],
    /// Process loopback: the process, to notice when it exits.
    process: HANDLE,
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            if !self.process.0.is_null() {
                let _ = CloseHandle(self.process);
            }
        }
    }
}

struct Track {
    spec: TrackSpec,
    enc: Option<Encoder>,
    dead: bool,
    start: i64,  // mix frame where this track began
    frames: i64, // AAC frames emitted
    pcm: Vec<i16>,
}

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

unsafe fn device_id(dev: &IMMDevice) -> String {
    match dev.GetId() {
        Ok(p) => {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            s
        }
        Err(_) => String::new(),
    }
}

/// Whether the device with this id is plugged in and enabled.
unsafe fn device_active(en: &IMMDeviceEnumerator, id: &str) -> bool {
    en.GetDevice(PCWSTR(HSTRING::from(id).as_ptr())).and_then(|d| d.GetState()).map(|s| s == DEVICE_STATE_ACTIVE).unwrap_or(false)
}

/// Opens `id`; a chosen device that isn't there (headset off, Link not running)
/// falls back to the Windows default, with the id marked "fallback:" so the
/// 3-second check can switch back once it returns.
unsafe fn open_device(en: &IMMDeviceEnumerator, id: &str, loopback: bool) -> Result<(Open, String)> {
    let default = || en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole);
    let (dev, fallback) = if id == "default" {
        (default()?, false)
    } else if device_active(en, id) {
        (en.GetDevice(PCWSTR(HSTRING::from(id).as_ptr()))?, false)
    } else {
        (default()?, true)
    };
    let id = if fallback { format!("fallback:{}", device_id(&dev)) } else { device_id(&dev) };
    let mut base_flags = 0u32;
    if loopback {
        base_flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    // First choice: let Windows convert to 48 kHz stereo float for us.
    let want = want_format();
    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let conv = base_flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let (client, channels, rate, float, bits) =
        if client.Initialize(AUDCLNT_SHAREMODE_SHARED, conv, 2_000_000, 0, &want.Format, None).is_ok() {
            (client, 2usize, RATE, true, 32u16)
        } else {
            // Fallback: device mix format, converted by us.
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let mf = client.GetMixFormat()?;
            let f = &*mf;
            let float = if f.wFormatTag as u32 == WAVE_FORMAT_EXTENSIBLE {
                let sf = std::ptr::read_unaligned(std::ptr::addr_of!((*(mf as *const WAVEFORMATEXTENSIBLE)).SubFormat));
                sf == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            } else {
                f.wFormatTag as u32 == WAVE_FORMAT_IEEE_FLOAT
            };
            let info = (f.nChannels as usize, f.nSamplesPerSec, float, f.wBitsPerSample);
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, 2_000_000, 0, mf, None);
            CoTaskMemFree(Some(mf as _));
            r?;
            (client, info.0, info.1, info.2, info.3)
        };
    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    Ok((Open { client, cap, channels, rate, float, bits, pos: 0.0, prev: [0.0; 2], process: HANDLE::default() }, id))
}

/// Signals an event when ActivateAudioInterfaceAsync finishes. Owns the event,
/// so a late callback after a timeout never touches a closed handle.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(HANDLE);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _op: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        unsafe { SetEvent(self.0) }
    }
}

impl Drop for Done {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Per-program capture (Windows 10 2004+): everything `pid` and its children play,
/// whichever output device they use.
unsafe fn open_process(pid: u32) -> Result<Open> {
    open_process_mode(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
}

/// Process loopback in either mode: only `pid`'s tree, or everything except it.
unsafe fn open_process_mode(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<Open> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: pid, ProcessLoopbackMode: mode },
        },
    };
    // The blob points at `params` on the stack, so this PROPVARIANT must never be
    // dropped: PROPVARIANT's Drop runs PropVariantClear, which would free that
    // stack memory and crash the process.
    let mut pv = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    (*pv.Anonymous.Anonymous).vt = VT_BLOB;
    (*pv.Anonymous.Anonymous).Anonymous.blob = BLOB { cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32, pBlobData: &params as *const _ as *mut u8 };
    let ev = CreateEventW(None, false, false, None)?;
    let handler: IActivateAudioInterfaceCompletionHandler = Done(ev).into();
    let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*pv as *const PROPVARIANT), &handler)?;
    if WaitForSingleObject(ev, 3000) != WAIT_OBJECT_0 {
        return Err(windows::core::Error::from_hresult(HRESULT(0x800705B4u32 as i32))); // timeout
    }
    let mut hr = HRESULT(0);
    let mut unk = None;
    op.GetActivateResult(&mut hr, &mut unk)?;
    hr.ok()?;
    let client: IAudioClient = unk.ok_or_else(|| windows::core::Error::from_hresult(HRESULT(0x80004003u32 as i32)))?.cast()?;
    let want = want_format();
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, 2_000_000, 0, &want.Format, None)?;
    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    let process = OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap_or_default();
    Ok(Open { client, cap, channels: 2, rate: RATE, float: true, bits: 32, pos: 0.0, prev: [0.0; 2], process })
}

/// (pid, parent pid, lower-case exe name) of every running process.
fn processes() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            out.push((e.th32ProcessID, e.th32ParentProcessID, from_wide(&e.szExeFile).to_ascii_lowercase()));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}


/// The top process of the first running program in `exes` (Spotify runs several
/// processes; excluding the top one's tree leaves them all out).
fn root_pid(procs: &[(u32, u32, String)], exes: &[String]) -> Option<u32> {
    for exe in exes {
        let mine: Vec<&(u32, u32, String)> = procs.iter().filter(|p| p.2 == *exe).collect();
        if let Some(p) = mine.iter().find(|p| !mine.iter().any(|q| q.0 == p.1)).or(mine.first()) {
            return Some(p.0);
        }
    }
    None
}

/// Find programs playing sound and give each its own track.
pub struct AutoApps {
    /// Lower-case exe names never given an app track (the game has its own).
    pub skip: Vec<String>,
    pub volume: f32,
}

const MAX_APPS: usize = 8;

/// A friendly track name for a program.
fn app_name(exe: &str, pid: u32) -> String {
    crate::gameinfo::display_name(exe, crate::devices::pid_path(pid).as_deref())
}

/// (lower-case exe name, process id) of programs with sound playing right now,
/// on any output device; one entry per exe name.
unsafe fn playing_apps(en: &IMMDeviceEnumerator, procs: &[(u32, u32, String)]) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    let me = GetCurrentProcessId();
    let Ok(col) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
    for i in 0..col.GetCount().unwrap_or(0) {
        let Ok(dev) = col.Item(i) else { continue };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
        let Ok(list) = mgr.GetSessionEnumerator() else { continue };
        for j in 0..list.GetCount().unwrap_or(0) {
            let Ok(s) = list.GetSession(j) else { continue };
            if s.GetState().ok() != Some(AudioSessionStateActive) {
                continue;
            }
            let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
            if s2.IsSystemSoundsSession() == S_OK {
                continue;
            }
            let pid = s2.GetProcessId().unwrap_or(0);
            if pid == 0 || pid == me {
                continue;
            }
            if let Some(p) = procs.iter().find(|p| p.0 == pid) {
                if !out.iter().any(|o| o.0 == p.2) {
                    out.push((p.2.clone(), pid));
                }
            }
        }
    }
    out
}

/// Read everything the device has, append to the 48 kHz stereo FIFO.
unsafe fn read_source(o: &mut Open, fifo: &mut VecDeque<f32>, heard: &mut bool) -> Result<()> {
    loop {
        let n = o.cap.GetNextPacketSize()?;
        if n == 0 {
            return Ok(());
        }
        let mut data = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        o.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
        let ch = o.channels.max(1);
        let sample = |i: usize, c: usize| -> f32 {
            if silent {
                return 0.0;
            }
            let idx = i * ch + c.min(ch - 1);
            match (o.float, o.bits) {
                (true, 32) => *(data as *const f32).add(idx),
                (false, 16) => *(data as *const i16).add(idx) as f32 / 32768.0,
                (false, 32) => *(data as *const i32).add(idx) as f32 / 2147483648.0,
                (false, 24) => {
                    let p = (data as *const u8).add(idx * 3);
                    let v = ((*p as i32) << 8 | (*p.add(1) as i32) << 16 | (*p.add(2) as i32) << 24) >> 8;
                    v as f32 / 8388608.0
                }
                _ => 0.0,
            }
        };
        for i in 0..frames as usize {
            let l = sample(i, 0);
            let r = if ch == 1 { l } else { sample(i, 1) };
            if !*heard && (l.abs() > 1e-4 || r.abs() > 1e-4) {
                *heard = true;
            }
            if o.rate == RATE {
                fifo.push_back(l);
                fifo.push_back(r);
            } else {
                // Linear resample: emit output samples between prev and (l,r).
                let step = o.rate as f64 / RATE as f64;
                while o.pos < 1.0 {
                    let t = o.pos as f32;
                    fifo.push_back(o.prev[0] + (l - o.prev[0]) * t);
                    fifo.push_back(o.prev[1] + (r - o.prev[1]) * t);
                    o.pos += step;
                }
                o.pos -= 1.0;
                o.prev = [l, r];
            }
        }
        o.cap.ReleaseBuffer(frames)?;
    }
}

pub fn run(specs: Vec<SourceSpec>, tracks: Vec<TrackSpec>, apps: Option<AutoApps>, buf: Shared, stop: Arc<AtomicBool>) -> std::result::Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            CoUninitialize();
            return Err(format!("Media Foundation start failed: {e}"));
        }
        let r = run_inner(specs, tracks, apps, buf, stop).map_err(|e| e.to_string());
        let _ = MFShutdown();
        CoUninitialize();
        r
    }
}

unsafe fn run_inner(specs: Vec<SourceSpec>, tracks: Vec<TrackSpec>, apps: Option<AutoApps>, buf: Shared, stop: Arc<AtomicBool>) -> Result<()> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let mut srcs: Vec<Src> = specs
        .into_iter()
        .map(|spec| Src { spec, open: None, fifo: VecDeque::with_capacity(MAX_FIFO * 4), primed: false, heard: false, retry_at: 0, opened_id: String::new(), ns: None })
        .collect();
    let mut tracks: Vec<Track> =
        tracks.into_iter().map(|spec| Track { spec, enc: None, dead: false, start: 0, frames: 0, pcm: Vec::with_capacity(RATE as usize / 5) }).collect();
    {
        let mut b = buf.lock().unwrap();
        b.has_audio = true;
        b.audio_names = tracks.iter().map(|t| t.spec.name.clone()).collect();
    }

    let base = now_100ns();
    let mut produced: i64 = 0; // frames mixed so far
    let mut cur = vec![(0f32, 0f32); srcs.len()];
    let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
    let mut last_check = 0i64;
    let mut known_apps: Vec<String> = Vec::new();

    while !stop.load(Ordering::Relaxed) {
        let due = -100_000i64; // 10 ms
        SetWaitableTimer(timer, &due, 0, None, None, false)?;
        WaitForSingleObject(timer, 1000);
        let now = now_100ns();

        // Every 3 s: follow the Windows default device, notice programs that closed.
        let check = now - last_check > 30_000_000;
        if check {
            last_check = now;
        }
        let mut procs: Option<Vec<(u32, u32, String)>> = None;

        // Programs playing sound get their own source and track. A program that
        // restarted (new process) is picked up again by the same track.
        if let Some(a) = apps.as_ref().filter(|_| check) {
            let list = procs.get_or_insert_with(processes);
            for (exe, pid) in playing_apps(&en, list) {
                if a.skip.contains(&exe) || exe == "audiodg.exe" || exe == "leanclip.exe" {
                    continue;
                }
                // Capture exactly the process Windows says is playing (Chrome and
                // Discord play everything through one audio process). Walking up to
                // a parent could take in the game too, if it was started from there.
                let root = pid;
                if known_apps.contains(&exe) {
                    for s in srcs.iter_mut().filter(|s| s.open.is_none()) {
                        if let Kind::Process { exes, pid: p } = &mut s.spec.kind {
                            if exes.first() == Some(&exe) && *p != root {
                                *p = root;
                                s.retry_at = 0;
                            }
                        }
                    }
                    continue;
                }
                if known_apps.len() >= MAX_APPS {
                    continue;
                }
                let name = app_name(&exe, root);
                log!("audio: {name} ({exe}, pid {root}) is playing sound, adding a track");
                known_apps.push(exe.clone());
                srcs.push(Src {
                    spec: SourceSpec { kind: Kind::Process { exes: vec![exe], pid: root }, volume: a.volume, label: name.clone(), denoise: 0.0 },
                    open: None,
                    fifo: VecDeque::with_capacity(MAX_FIFO * 4),
                    primed: false,
                    heard: false,
                    retry_at: 0,
                    opened_id: String::new(),
                    ns: None,
                });
                cur.push((0.0, 0.0));
                tracks.push(Track {
                    spec: TrackSpec { name: name.clone(), inputs: vec![srcs.len() - 1], always: false, bytes_per_sec: 16_000 },
                    enc: None,
                    dead: false,
                    start: 0,
                    frames: 0,
                    pcm: Vec::with_capacity(RATE as usize / 5),
                });
                buf.lock().unwrap().audio_names.push(name);
            }
        }

        for s in srcs.iter_mut() {
            // Desktop sound minus excluded programs: switch between normal loopback and
            // "everything except X" as X starts and exits.
            if let Kind::Device { loopback: true, exclude, .. } = &s.spec.kind {
                if check && !exclude.is_empty() {
                    let want = root_pid(procs.get_or_insert_with(processes), exclude).map(|p| format!("ex:{p}"));
                    let have = s.opened_id.starts_with("ex:").then(|| s.opened_id.clone());
                    if s.open.is_some() && want != have {
                        log!("audio: {} - reopening desktop audio", if want.is_some() { "excluded program started" } else { "excluded program closed" });
                        s.open = None;
                        s.retry_at = 0;
                    }
                }
            }
            if check && s.open.is_some() && !s.opened_id.starts_with("ex:") {
                if let Kind::Device { id, loopback, .. } = &s.spec.kind {
                    if s.opened_id.starts_with("fallback:") && device_active(&en, id) {
                        log!("audio: {} is back, switching to it", s.spec.label);
                        s.open = None;
                    } else if id == "default" {
                        let flow = if *loopback { eRender } else { eCapture };
                        if let Ok(d) = en.GetDefaultAudioEndpoint(flow, eConsole) {
                            if device_id(&d) != s.opened_id {
                                log!("audio: default device changed, reopening");
                                s.open = None;
                            }
                        }
                    }
                }
                if s.open.as_ref().map(|o| !o.process.0.is_null() && WaitForSingleObject(o.process, 0) == WAIT_OBJECT_0).unwrap_or(false) {
                    log!("audio: {} closed", s.spec.label);
                    s.open = None;
                    s.retry_at = now + 20_000_000;
                    // An app is found again the next time it plays sound.
                    if let Kind::Process { exes, pid } = &mut s.spec.kind {
                        if !exes.is_empty() {
                            *pid = 0;
                        }
                    }
                }
            }
            if s.open.is_none() && now >= s.retry_at {
                let r = match &s.spec.kind {
                    Kind::Device { id, loopback, exclude } => {
                        let ex = if *loopback && !exclude.is_empty() { root_pid(procs.get_or_insert_with(processes), exclude) } else { None };
                        match ex {
                            Some(pid) => {
                                log!("audio: desktop audio leaves out {} (pid {pid})", exclude.join(", "));
                                open_process_mode(pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE).map(|o| Some((o, format!("ex:{pid}"))))
                            }
                            None => open_device(&en, id, *loopback).map(Some),
                        }
                    }
                    Kind::Process { pid, .. } => match *pid {
                        0 => Ok(None), // not playing; the app scan sets the pid
                        pid => open_process(pid).map(|o| Some((o, pid.to_string()))),
                    },
                };
                match r {
                    Ok(Some((o, id))) => {
                        log!("audio: opened {} ({} ch, {} Hz{}{})", s.spec.label, o.channels, o.rate, if o.rate == RATE { "" } else { ", resampling" },
                            if id.starts_with("fallback:") { "; chosen device not found, using the Windows default" } else { "" });
                        s.open = Some(o);
                        s.opened_id = id;
                        s.fifo.clear();
                        s.primed = false;
                    }
                    Ok(None) => s.retry_at = now + 20_000_000,
                    Err(e) => {
                        log!("audio: open {} failed: {e}", s.spec.label);
                        s.retry_at = now + 30_000_000;
                    }
                }
            }
            if let Some(o) = s.open.as_mut() {
                let r = match s.spec.denoise > 0.0 {
                    true => {
                        let wet = s.spec.denoise;
                        let ns = s.ns.get_or_insert_with(|| Denoise::new(wet));
                        let r = read_source(o, &mut ns.raw, &mut s.heard);
                        ns.run(&mut s.fifo);
                        r
                    }
                    false => read_source(o, &mut s.fifo, &mut s.heard),
                };
                if let Err(e) = r {
                    log!("audio: {} lost: {e}", s.spec.label);
                    s.open = None;
                    s.retry_at = now + 20_000_000;
                }
            }
        }

        // Mix up to (now - LAG).
        let target = ((now - base - LAG).max(0) as i128 * RATE as i128 / 10_000_000) as i64;
        let n = (target - produced).clamp(0, RATE as i64) as usize;
        if n == 0 {
            continue;
        }
        for s in srcs.iter_mut() {
            let have = s.fifo.len() / 2;
            if !s.primed && have >= PRIME {
                s.primed = true;
            }
            if s.primed && have > MAX_FIFO + n {
                let drop = (have - PRIME - n) * 2;
                s.fifo.drain(..drop);
            }
        }
        // Start a track once it has something to say (the mix starts at once).
        for t in tracks.iter_mut() {
            if t.enc.is_none() && !t.dead && (t.spec.always || t.spec.inputs.iter().any(|&i| srcs[i].primed && srcs[i].heard)) {
                match Encoder::new(t.spec.bytes_per_sec) {
                    Ok(e) => {
                        log!("audio: track \"{}\" started", t.spec.name);
                        t.enc = Some(e);
                        t.start = produced;
                    }
                    Err(e) => {
                        log!("audio: AAC encoder for \"{}\" failed: {e}", t.spec.name);
                        t.dead = true;
                    }
                }
            }
        }
        for _ in 0..n {
            for (i, s) in srcs.iter_mut().enumerate() {
                cur[i] = (0.0, 0.0);
                if !s.primed {
                    continue;
                }
                if s.fifo.len() >= 2 {
                    let l = s.fifo.pop_front().unwrap() * s.spec.volume;
                    let r = s.fifo.pop_front().unwrap() * s.spec.volume;
                    cur[i] = (l, r);
                } else {
                    s.primed = false; // underflow: re-prime
                }
            }
            for t in tracks.iter_mut().filter(|t| t.enc.is_some()) {
                let (mut l, mut r) = (0f32, 0f32);
                for &i in &t.spec.inputs {
                    l += cur[i].0;
                    r += cur[i].1;
                }
                t.pcm.push((l.clamp(-1.0, 1.0) * 32767.0) as i16);
                t.pcm.push((r.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
        }
        for (ti, t) in tracks.iter_mut().enumerate() {
            let Some(enc) = &t.enc else { continue };
            let ts = (produced - t.start) * 10_000_000 / RATE as i64;
            let (start, frames) = (t.start, &mut t.frames);
            let mut sink = |d: &[u8]| {
                let ts = base + (start + *frames * 1024) * 10_000_000 / RATE as i64;
                *frames += 1;
                buf.lock().unwrap().push_audio(Packet { ts, key: true, track: ti as u8, data: Arc::from(d) });
            };
            enc.drain(&mut sink)?;
            enc.feed(&t.pcm, ts)?;
            enc.drain(&mut sink)?;
            t.pcm.clear();
        }
        produced += n as i64;
    }
    drop(srcs);
    let _ = CloseHandle(timer);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoise_cuts_steady_hiss() {
        let mut d = Denoise::new(1.0);
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        for _ in 0..48_000 * 10 {
            let v = noise() * 0.005;
            d.raw.push_back(v);
            d.raw.push_back(v);
        }
        let mut out = VecDeque::new();
        d.run(&mut out);
        assert_eq!(out.len(), 48_000 * 10 * 2);
        // Skip the first 7 s while RNNoise adapts to the noise (it takes a few seconds).
        let tail: Vec<f32> = out.iter().skip(48_000 * 2 * 7).copied().collect();
        let rms = (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt();
        let in_rms = 0.005 / 3f32.sqrt();
        println!("hiss in {:.1} dB, out {:.1} dB", 20.0 * in_rms.log10(), 20.0 * rms.log10());
        assert!(rms < in_rms * 0.25, "hiss only went from {in_rms} to {rms}");
    }

    /// The strength slider mixes the raw mic back in, delayed by one frame; that
    /// only lines up if RNNoise's output lags its input by exactly one frame.
    #[test]
    fn denoise_lag_is_one_frame() {
        let mut d = Denoise::new(1.0);
        // A speech-like signal: a 200 Hz buzz with harmonics, switched on and off.
        let n = 48_000 * 3;
        let input: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                let on = if (i / 9_600) % 2 == 0 { 1.0 } else { 0.0 };
                on * (1..8).map(|h| (t * 200.0 * h as f32 * std::f32::consts::TAU).sin() / h as f32).sum::<f32>() * 0.2
            })
            .collect();
        for &v in &input {
            d.raw.push_back(v);
            d.raw.push_back(v);
        }
        let mut out = VecDeque::new();
        d.run(&mut out);
        let out: Vec<f32> = out.iter().step_by(2).copied().collect();
        let corr = |lag: usize| (48_000..n - 1000).map(|i| input[i - lag] * out[i]).sum::<f32>();
        let best = (0..1000).max_by(|&a, &b| corr(a).total_cmp(&corr(b))).unwrap();
        println!("best lag {best}");
        assert!((best as i32 - nnnoiseless::FRAME_SIZE as i32).abs() <= 2, "lag {best}");
    }
}
