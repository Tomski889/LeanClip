//! Test source for frame-rate checks: a window that changes colour on every
//! vsync (so it runs at the monitor's refresh rate) and shows its rate in the
//! title. `cargo run --release --example fps_source`
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

/// A quiet 440 Hz tone on the default output, so per-program audio capture
/// has something to record (`FPS_TONE=1`).
fn tone() -> Result<()> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = WAVEFORMATEX { wFormatTag: 3, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 48000 * 8, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 1_000_000, 0, &fmt, None)?;
        let size = client.GetBufferSize()?;
        let rc: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        let hz: f32 = std::env::var("FPS_TONE").ok().and_then(|v| v.parse().ok()).filter(|&f: &f32| f > 20.0).unwrap_or(440.0);
        let mut n = 0u64;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let free = size - client.GetCurrentPadding()?;
            if free == 0 {
                continue;
            }
            let p = rc.GetBuffer(free)? as *mut f32;
            for i in 0..free as usize {
                let v = (n as f32 * hz * std::f32::consts::TAU / 48000.0).sin() * 0.03;
                *p.add(i * 2) = v;
                *p.add(i * 2 + 1) = v;
                n += 1;
            }
            rc.ReleaseBuffer(free, 0)?;
        }
    }
}

fn main() -> Result<()> {
    if std::env::var("FPS_TONE").is_ok() {
        std::thread::spawn(|| {
            if let Err(e) = tone() {
                eprintln!("tone: {e}");
            }
        });
    }
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst.into(), lpszClassName: w!("FpsSource"), ..Default::default() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("FpsSource"), w!("fps source"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 1280, 760, None, None, Some(hinst.into()), None)?;
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
        let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.unwrap(), ctx.unwrap());
        let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let sc = factory.CreateSwapChainForHwnd(&dev, h, &desc, None, None)?;
        let back: ID3D11Texture2D = sc.GetBuffer(0)?;
        let mut rtv = None;
        dev.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
        let rtv = rtv.unwrap();
        let (mut n, mut count, mut t0) = (0u64, 0u32, std::time::Instant::now());
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                DispatchMessageW(&msg);
            }
            n += 1;
            let f = (n % 180) as f32 / 180.0;
            ctx.ClearRenderTargetView(&rtv, &[f, 1.0 - f, (n % 7) as f32 / 7.0, 1.0]);
            sc.Present(1, DXGI_PRESENT(0)).ok()?;
            count += 1;
            if t0.elapsed().as_secs_f32() >= 1.0 {
                let t = format!("fps source {count} fps\0").encode_utf16().collect::<Vec<_>>();
                let _ = SetWindowTextW(h, PCWSTR(t.as_ptr()));
                count = 0;
                t0 = std::time::Instant::now();
            }
        }
    }
}
