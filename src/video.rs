//! Video: Windows Graphics Capture -> GPU colour convert/scale (D3D11 video
//! processor, BGRA -> NV12) -> hardware H.264 MFT (NVENC/AMF/QSV) -> ring buffer.
//! Frames never leave the GPU; only compressed packets reach system RAM.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::{Interface, Result, GUID, PCWSTR};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
    TIMER_ALL_ACCESS,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use crate::devices::Target;
use crate::log;
use crate::mux::nals;
use crate::ring::{Packet, Shared, VideoInfo};
use crate::util::now_100ns;

pub struct VideoParams {
    pub target: Target,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub cursor: bool,
    pub gpu: bool,
    pub hevc: bool,
}

#[derive(Default)]
pub struct Stats {
    /// frames Windows delivered (the source's real frame rate)
    pub arrived: AtomicU64,
    pub encoded: AtomicU64,
    /// frames thrown away because the encoder wasn't ready
    pub dropped: AtomicU64,
}

const NV12_POOL: usize = 6;
/// Captured frames Windows may queue for us; 3 absorbs timing jitter at high FPS.
const POOL_FRAMES: i32 = 3;

fn even(x: i32) -> u32 {
    ((x.max(2) as u32) & !1).min(4096)
}

struct Vp {
    enumr: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    out_views: Vec<ID3D11VideoProcessorOutputView>,
    in_w: u32,
    in_h: u32,
}

unsafe fn make_vp(
    vdev: &ID3D11VideoDevice,
    vctx: &ID3D11VideoContext,
    nv12: &[ID3D11Texture2D],
    in_w: u32,
    in_h: u32,
    ow: u32,
    oh: u32,
    fps: u32,
) -> Result<Vp> {
    let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL { Numerator: fps, Denominator: 1 },
        InputWidth: in_w,
        InputHeight: in_h,
        OutputFrameRate: DXGI_RATIONAL { Numerator: fps, Denominator: 1 },
        OutputWidth: ow,
        OutputHeight: oh,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    };
    let enumr = vdev.CreateVideoProcessorEnumerator(&desc)?;
    let vp = vdev.CreateVideoProcessor(&enumr, 0)?;
    // Input: full-range RGB. Output: BT.709 limited-range YCbCr.
    let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
    let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
    vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &in_cs);
    vctx.VideoProcessorSetOutputColorSpace(&vp, &out_cs);
    vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
    vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
    // Letterbox: keep aspect ratio inside the fixed output size.
    let (sw, sh) = (in_w as f64, in_h as f64);
    let scale = (ow as f64 / sw).min(oh as f64 / sh);
    let dw = ((sw * scale).round() as i32).min(ow as i32);
    let dh = ((sh * scale).round() as i32).min(oh as i32);
    let dx = (ow as i32 - dw) / 2;
    let dy = (oh as i32 - dh) / 2;
    vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&RECT { left: 0, top: 0, right: in_w as i32, bottom: in_h as i32 }));
    vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh }));
    vctx.VideoProcessorSetOutputTargetRect(&vp, false, None);
    let bg = D3D11_VIDEO_COLOR {
        Anonymous: D3D11_VIDEO_COLOR_0 { YCbCr: D3D11_VIDEO_COLOR_YCbCrA { Y: 0.0625, Cb: 0.5, Cr: 0.5, A: 1.0 } },
    };
    vctx.VideoProcessorSetOutputBackgroundColor(&vp, true, &bg);
    let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
    };
    let mut out_views = Vec::new();
    for t in nv12 {
        let mut ov = None;
        vdev.CreateVideoProcessorOutputView(t, &enumr, &ovd, Some(&mut ov))?;
        out_views.push(ov.unwrap());
    }
    Ok(Vp { enumr, vp, out_views, in_w, in_h })
}

struct Encoder {
    t: IMFTransform,
    /// Hardware encoders are asynchronous and talk through events.
    events: Option<IMFMediaEventGenerator>,
    _mgr: Option<IMFDXGIDeviceManager>,
    name: String,
    provides_samples: bool,
    api: Option<ICodecAPI>,
    out_size: u32,
}

fn var_u32(v: u32) -> VARIANT {
    VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_UI4, Anonymous: VARIANT_0_0_0 { ulVal: v }, ..Default::default() }) } }
}

fn var_bool(v: bool) -> VARIANT {
    let b = windows::Win32::Foundation::VARIANT_BOOL(if v { -1 } else { 0 });
    VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_BOOL, Anonymous: VARIANT_0_0_0 { boolVal: b }, ..Default::default() }) } }
}

unsafe fn set_codec(api: &ICodecAPI, g: &GUID, v: VARIANT) {
    if let Err(e) = api.SetValue(g, &v) {
        log!("codec option {:?} not accepted: {e}", g);
    }
}

unsafe fn mft_name(act: &IMFActivate) -> String {
    let mut p = windows::core::PWSTR::null();
    let mut len = 0u32;
    if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_ok() {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    } else {
        "video encoder".into()
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_encoder(act: &IMFActivate, device: &ID3D11Device, hw: bool, hevc: bool, ow: u32, oh: u32, fps: u32, bitrate: u32) -> Result<Encoder> {
    let name = mft_name(act);
    let t: IMFTransform = act.ActivateObject()?;
    let mut mgr_keep = None;
    if hw {
        let attrs = t.GetAttributes()?;
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        let mut token = 0u32;
        let mut mgr = None;
        MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
        let mgr = mgr.unwrap();
        mgr.ResetDevice(device, token)?;
        t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;
        mgr_keep = Some(mgr);
    }

    if let Ok(api) = t.cast::<ICodecAPI>() {
        set_codec(&api, &CODECAPI_AVEncCommonRateControlMode, var_u32(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32));
        set_codec(&api, &CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate));
        set_codec(&api, &CODECAPI_AVEncCommonMaxBitRate, var_u32(bitrate / 2 * 3));
        set_codec(&api, &CODECAPI_AVEncMPVGOPSize, var_u32(fps * 2));
        if !hw {
            set_codec(&api, &CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0u32));
        }
        set_codec(&api, &CODECAPI_AVLowLatencyMode, var_bool(true));
    }

    let ot = MFCreateMediaType()?;
    ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ot.SetGUID(&MF_MT_SUBTYPE, if hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
    ot.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
    ot.SetUINT64(&MF_MT_FRAME_SIZE, ((ow as u64) << 32) | oh as u64)?;
    ot.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    ot.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    ot.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    let profile = if hevc { eAVEncH265VProfile_Main_420_8.0 as u32 } else { eAVEncH264VProfile_High.0 as u32 };
    ot.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
    t.SetOutputType(0, &ot, 0)?;

    let it = MFCreateMediaType()?;
    it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    it.SetUINT64(&MF_MT_FRAME_SIZE, ((ow as u64) << 32) | oh as u64)?;
    it.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    if !hw {
        it.SetUINT32(&MF_MT_DEFAULT_STRIDE, ow)?;
    }
    t.SetInputType(0, &it, 0)?;

    let _ = t.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0); // the CPU H.264 encoder refuses this before streaming
    t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    let info = t.GetOutputStreamInfo(0)?;
    let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
    let events = if hw { Some(t.cast::<IMFMediaEventGenerator>()?) } else { None };
    let api = t.cast::<ICodecAPI>().ok();
    Ok(Encoder { t, events, _mgr: mgr_keep, name, provides_samples, api, out_size: info.cbSize.max(ow * oh * 3 / 2) })
}

unsafe fn enum_encoders(hw: bool, hevc: bool) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 } };
    let flags = if hw { MFT_ENUM_FLAG_HARDWARE } else { MFT_ENUM_FLAG_SYNCMFT } | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut acts, &mut n).is_err() || acts.is_null() {
        return Vec::new();
    }
    let v = std::slice::from_raw_parts_mut(acts, n as usize).iter_mut().filter_map(|a| a.take()).collect();
    CoTaskMemFree(Some(acts as _));
    v
}

#[allow(clippy::too_many_arguments)]
unsafe fn create_encoder(device: &ID3D11Device, gpu: bool, hevc: bool, ow: u32, oh: u32, fps: u32, bitrate: u32) -> Result<Encoder> {
    let mut last = windows::core::Error::from_hresult(MF_E_TOPO_CODEC_NOT_FOUND);
    if gpu {
        let list = enum_encoders(true, hevc);
        // Prefer the encoder that sits on the same GPU as our D3D device.
        let luid = device
            .cast::<IDXGIDevice>()
            .and_then(|d| d.GetAdapter())
            .and_then(|a| a.GetDesc())
            .map(|d| ((d.AdapterLuid.HighPart as u64) << 32) | d.AdapterLuid.LowPart as u64)
            .ok();
        let mut ordered: Vec<&IMFActivate> = list.iter().collect();
        ordered.sort_by_key(|a| a.GetUINT64(&MFT_ENUM_ADAPTER_LUID).ok() != luid);
        for a in ordered {
            match try_encoder(a, device, true, hevc, ow, oh, fps, bitrate) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    log!("GPU encoder {} failed: {e}", mft_name(a));
                    last = e;
                }
            }
        }
        log!("no GPU encoder accepted these settings; falling back to the CPU encoder");
    }
    for a in enum_encoders(false, hevc).iter() {
        match try_encoder(a, device, false, hevc, ow, oh, fps, bitrate) {
            Ok(mut e) => {
                e.name = format!("{} (CPU{})", e.name, if gpu { " fallback" } else { "" });
                return Ok(e);
            }
            Err(e) => {
                log!("CPU encoder {} failed: {e}", mft_name(a));
                last = e;
            }
        }
    }
    Err(last)
}

pub fn run(p: VideoParams, buf: Shared, stop: Arc<AtomicBool>, stats: Arc<Stats>) -> std::result::Result<(), String> {
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            return Err(format!("Media Foundation start failed: {e}"));
        }
        let r = run_inner(p, buf, stop, stats).map_err(|e| e.to_string());
        let _ = MFShutdown();
        r
    }
}

unsafe fn run_inner(p: VideoParams, buf: Shared, stop: Arc<AtomicBool>, stats: Arc<Stats>) -> Result<()> {
    let fps = p.fps.max(1);
    let mut device = None;
    let mut ctx = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut ctx),
    )?;
    let device = device.unwrap();
    let ctx = ctx.unwrap();
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    let vdev: ID3D11VideoDevice = device.cast()?;
    let vctx: ID3D11VideoContext = ctx.cast()?;

    let dxgi: IDXGIDevice = device.cast()?;
    let d3d: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;

    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let (item, hwnd): (GraphicsCaptureItem, Option<HWND>) = match &p.target {
        Target::Monitor { hmon, .. } => (interop.CreateForMonitor(HMONITOR(*hmon as _))?, None),
        Target::Window { hwnd, .. } => {
            let h = HWND(*hwnd as _);
            (interop.CreateForWindow(h)?, Some(h))
        }
        Target::Idle => return Ok(()),
    };
    let size = item.Size()?;
    let (ow, oh) = if p.height == 0 || p.height as i32 >= size.Height {
        (even(size.Width), even(size.Height))
    } else {
        (even((size.Width as i64 * p.height as i64 / size.Height.max(1) as i64) as i32), even(p.height as i32))
    };

    // NV12 targets for the encoder.
    let td = D3D11_TEXTURE2D_DESC {
        Width: ow,
        Height: oh,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut nv12 = Vec::new();
    for _ in 0..NV12_POOL {
        let mut t = None;
        device.CreateTexture2D(&td, None, Some(&mut t))?;
        nv12.push(t.unwrap());
    }

    let enc = create_encoder(&device, p.gpu, p.hevc, ow, oh, fps, p.bitrate)?;
    log!("video: {} {}x{} -> {}x{} @{} fps, {} kbps {} via {}", p.target.short_name(), size.Width, size.Height, ow, oh, fps, p.bitrate / 1000, if p.hevc { "H.265" } else { "H.264" }, enc.name);
    // CPU encoders need the frame in system memory: one small staging texture.
    let staging = if enc.events.is_none() {
        let sd = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..td };
        let mut t = None;
        device.CreateTexture2D(&sd, None, Some(&mut t))?;
        t
    } else {
        None
    };
    let hevc = p.hevc;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, POOL_FRAMES, size)?;
    let mut pool_size = size;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(p.cursor);
    if let Err(e) = session.SetIsBorderRequired(false) {
        log!("video: could not hide the capture border: {e}");
    }
    // Half the frame time: Windows rounds this up to whole monitor refreshes, so the
    // exact frame time could halve the rate (144 on a 180 Hz screen -> 90). The
    // frame-grid snapping below keeps the output at the chosen FPS.
    if let Err(e) = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000_000 / fps as i64 / 2 }) {
        log!("video: MinUpdateInterval not supported: {e}");
    }
    session.StartCapture()?;

    let base = now_100ns();
    let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
    let interval = 10_000_000 / fps as i64;
    // Wake up when Windows delivers a frame (event-driven, no polling). The
    // capture session's MinUpdateInterval already limits frames to the chosen FPS.
    let arrived = CreateEventW(None, false, false, PCWSTR::null())?;
    let ev = arrived.0 as isize;
    let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        let _ = SetEvent(HANDLE(ev as _));
        Ok(())
    }))?;
    // Software encoders are synchronous: always ready for input.
    let mut need: u32 = if enc.events.is_none() { 1 } else { 0 };
    let mut vp: Option<Vp> = None;
    let mut slot = 0usize;
    let mut last_ts = i64::MIN;
    let mut last_force = i64::MIN;
    let mut last_alive_check = now_100ns();
    let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
    };

    let result: Result<()> = (|| {
        while !stop.load(Ordering::Relaxed) {
            WaitForSingleObject(arrived, 250);
            let now = now_100ns();

            // Window gone (game closed)? Let the controller pick a new target.
            if let Some(h) = hwnd {
                if now - last_alive_check > 5_000_000 {
                    last_alive_check = now;
                    if !IsWindow(Some(h)).as_bool() {
                        log!("video: captured window closed");
                        return Ok(());
                    }
                }
            }

            drain_events(&enc, &buf, base, &mut need, ow, oh, fps, hevc)?;

            let mut latest = None;
            while let Ok(f) = pool.TryGetNextFrame() {
                stats.arrived.fetch_add(1, Ordering::Relaxed);
                latest = Some(f);
            }
            let Some(frame) = latest else { continue };

            let cs = frame.ContentSize()?;
            if cs.Width != pool_size.Width || cs.Height != pool_size.Height {
                if cs.Width > 0 && cs.Height > 0 {
                    pool.Recreate(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, POOL_FRAMES, SizeInt32 { Width: cs.Width, Height: cs.Height })?;
                    pool_size = cs;
                }
                continue;
            }
            if need == 0 && enc.events.is_some() {
                // The hardware encoder asks for input asynchronously and is often a
                // moment late; give it up to half a frame before dropping this one.
                let give_up = now_100ns() + interval / 2;
                while need == 0 && now_100ns() < give_up {
                    SetWaitableTimer(timer, &-5_000i64, 0, None, None, false)?;
                    WaitForSingleObject(timer, 5);
                    drain_events(&enc, &buf, base, &mut need, ow, oh, fps, hevc)?;
                }
            }
            if need == 0 {
                stats.dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // Snap capture time onto the frame grid so clips are clean constant-rate video.
            let raw = frame.SystemRelativeTime()?.Duration;
            let mut ts = base + (raw - base + interval / 2).div_euclid(interval) * interval;
            if ts <= last_ts {
                ts = last_ts + interval;
            }
            if ts > raw + interval {
                continue;
            }
            let tex: ID3D11Texture2D = frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            let in_w = (cs.Width as u32).min(d.Width);
            let in_h = (cs.Height as u32).min(d.Height);
            if vp.as_ref().map(|v| v.in_w != in_w || v.in_h != in_h).unwrap_or(true) {
                vp = Some(make_vp(&vdev, &vctx, &nv12, in_w, in_h, ow, oh, fps)?);
            }
            let v = vp.as_ref().unwrap();
            let mut iv = None;
            vdev.CreateVideoProcessorInputView(&tex, &v.enumr, &ivd, Some(&mut iv))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(iv),
                ..Default::default()
            };
            let blt = vctx.VideoProcessorBlt(&v.vp, &v.out_views[slot], 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            drop(frame);
            blt?;

            let s = MFCreateSample()?;
            if let Some(st) = &staging {
                // CPU path: copy NV12 back from the GPU into a tightly packed buffer.
                ctx.CopyResource(st, &nv12[slot]);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
                let size = (ow * oh * 3 / 2) as usize;
                let mb = MFCreateMemoryBuffer(size as u32)?;
                let mut dst = std::ptr::null_mut();
                mb.Lock(&mut dst, None, None)?;
                let src = m.pData as *const u8;
                let pitch = m.RowPitch as usize;
                for row in 0..(oh as usize * 3 / 2) {
                    std::ptr::copy_nonoverlapping(src.add(row * pitch), dst.add(row * ow as usize), ow as usize);
                }
                mb.Unlock()?;
                ctx.Unmap(st, 0);
                mb.SetCurrentLength(size as u32)?;
                s.AddBuffer(&mb)?;
            } else {
                let mb = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &nv12[slot], 0, false)?;
                if let Ok(b2) = mb.cast::<IMF2DBuffer>() {
                    if let Ok(len) = b2.GetContiguousLength() {
                        let _ = mb.SetCurrentLength(len);
                    }
                }
                s.AddBuffer(&mb)?;
            }
            s.SetSampleTime(ts - base)?;
            s.SetSampleDuration(interval)?;
            // Static scenes deliver few frames, so a frame-count GOP can span many
            // seconds. Force a keyframe every ~2 s of real time to keep clip starts exact.
            let last_key = buf.lock().unwrap().last_key;
            if ts - last_key > 21_000_000 && ts - last_force > 21_000_000 {
                if let Some(api) = &enc.api {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &var_u32(1));
                }
                last_force = ts;
            }
            if enc.events.is_none() {
                while pull_output(&enc, &buf, base, ow, oh, fps, hevc)? {}
                enc.t.ProcessInput(0, &s, 0)?;
                while pull_output(&enc, &buf, base, ow, oh, fps, hevc)? {}
            } else {
                enc.t.ProcessInput(0, &s, 0)?;
                need -= 1;
            }
            last_ts = ts;
            slot = (slot + 1) % NV12_POOL;
            stats.encoded.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    })();

    let _ = pool.RemoveFrameArrived(token);
    let _ = CloseHandle(arrived);
    let _ = session.Close();
    let _ = pool.Close();
    let _ = enc.t.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
    let _ = enc.t.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    let _ = windows::Win32::Foundation::CloseHandle(timer);
    result
}

#[allow(clippy::too_many_arguments)]
unsafe fn drain_events(enc: &Encoder, buf: &Shared, base: i64, need: &mut u32, ow: u32, oh: u32, fps: u32, hevc: bool) -> Result<()> {
    let Some(events) = &enc.events else { return Ok(()) };
    loop {
        let ev = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
            Ok(e) => e,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
            Err(e) => return Err(e),
        };
        let ty = ev.GetType()?;
        if ty == METransformNeedInput.0 as u32 {
            *need += 1;
        } else if ty == METransformHaveOutput.0 as u32 {
            pull_output(enc, buf, base, ow, oh, fps, hevc)?;
        }
    }
}

fn nal_type(n: &[u8], hevc: bool) -> u8 {
    if hevc { (n[0] >> 1) & 0x3f } else { n[0] & 0x1f }
}

/// Take one encoded frame from the encoder. Returns false when it has nothing.
#[allow(clippy::too_many_arguments)]
unsafe fn pull_output(enc: &Encoder, buf: &Shared, base: i64, ow: u32, oh: u32, fps: u32, hevc: bool) -> Result<bool> {
    let mine = if enc.provides_samples {
        None
    } else {
        let s = MFCreateSample()?;
        s.AddBuffer(&MFCreateMemoryBuffer(enc.out_size)?)?;
        Some(s)
    };
    let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(mine), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
    let mut status = 0u32;
    let r = enc.t.ProcessOutput(0, &mut out, &mut status);
    let sample = ManuallyDrop::take(&mut out[0].pSample);
    let _events = ManuallyDrop::take(&mut out[0].pEvents);
    match r {
        Ok(()) => {}
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
            let nt = enc.t.GetOutputAvailableType(0, 0)?;
            enc.t.SetOutputType(0, &nt, 0)?;
            return Ok(true);
        }
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
        Err(e) => return Err(e),
    }
    let Some(s) = sample else { return Ok(false) };
    let ts = s.GetSampleTime().unwrap_or(0) + base;
    let mb = s.ConvertToContiguousBuffer()?;
    let mut ptr = std::ptr::null_mut();
    let mut len = 0u32;
    mb.Lock(&mut ptr, None, Some(&mut len))?;
    if len == 0 {
        mb.Unlock()?;
        return Ok(true);
    }
    let bytes = std::slice::from_raw_parts(ptr, len as usize);
    let units = nals(bytes);
    let irap = |n: &&[u8]| {
        let t = nal_type(n, hevc);
        if hevc { (16..=23).contains(&t) } else { t == 5 }
    };
    let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 || units.iter().any(irap);
    let mut b = buf.lock().unwrap();
    if b.info.is_none() {
        let find = |t: u8| units.iter().find(|n| nal_type(n, hevc) == t).map(|n| n.to_vec());
        let (vps, sps, pps) = if hevc { (find(32), find(33), find(34)) } else { (Some(Vec::new()), find(7), find(8)) };
        if let (Some(vps), Some(sps), Some(pps)) = (vps, sps, pps) {
            b.info = Some(VideoInfo { width: ow, height: oh, fps, hevc, vps, sps, pps });
        }
    }
    // Don't store anything until the stream starts with a keyframe we can decode.
    if b.info.is_some() && (key || !b.video.is_empty()) {
        let data: Arc<[u8]> = Arc::from(bytes);
        b.push_video(Packet { ts, key, track: 0, data });
    }
    drop(b);
    mb.Unlock()?;
    Ok(true)
}
