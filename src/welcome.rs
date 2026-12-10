//! First start: a small window in LeanClip's look that asks where clips should go.
//! It only exists until the user presses Start; nothing is kept afterwards.

use std::cell::RefCell;

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ui::*;

const W: i32 = 560;
const H: i32 = 290;

struct St {
    folder: String,
    k: f32,
    hover: u8, // 0 none, 1 Change folder, 2 Start
    canvas: Option<Canvas>,
    f_title: HFONT,
    f_body: HFONT,
    f_bold: HFONT,
    f_small: HFONT,
    icon: HICON,
}

thread_local! { static ST: RefCell<Option<St>> = const { RefCell::new(None) }; }

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.borrow_mut().as_mut().map(f))
}

/// Show the welcome window and return the folder the user chose (or `default`).
pub fn ask_folder(default: &str) -> String {
    unsafe {
        let lk = theme();
        let k = GetDpiForSystem() as f32 / 96.0;
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("LeanClipWelcome");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: crate::app_icon(32),
            ..Default::default()
        });
        let style = WS_CAPTION | WS_SYSMENU;
        let mut r = RECT { left: 0, top: 0, right: (W as f32 * k) as i32, bottom: (H as f32 * k) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), GetDpiForSystem());
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let font_k = |px, wt| font(px, wt, k);
        ST.with(|s| {
            *s.borrow_mut() = Some(St {
                folder: default.to_string(),
                k,
                hover: 0,
                canvas: Canvas::new((W as f32 * k) as i32, (H as f32 * k) as i32),
                f_title: font_k(24, 700),
                f_body: font_k(15, 400),
                f_bold: font_k(15, 600),
                f_small: font_k(13, 400),
                icon: crate::app_icon(64),
            })
        });
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("Welcome to LeanClip"), style, (sw - ww) / 2, (sh - wh) / 2, ww, wh, None, None, Some(hinst), None) else {
            return default.to_string();
        };
        let dark: i32 = (!lk.light) as i32;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let cap = cref(lk.bg);
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &cap as *const _ as _, 4);
        let edge = cref(lk.card_edge);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &edge as *const _ as _, 4);
        render();
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        // Our own loop until the window closes (the app's loop hasn't started yet).
        let mut msg = MSG::default();
        while IsWindow(Some(h)).as_bool() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let st = ST.with(|s| s.borrow_mut().take());
        let _ = UnregisterClassW(class, Some(hinst));
        match st {
            Some(st) => {
                for f in [st.f_title, st.f_body, st.f_bold, st.f_small] {
                    let _ = DeleteObject(f.into());
                }
                let _ = DestroyIcon(st.icon);
                st.folder
            }
            None => default.to_string(),
        }
    }
}

fn rects(k: f32) -> (RECT, RECT, RECT) {
    let s = |v: i32| (v as f32 * k).round() as i32;
    let path = RECT { left: s(28), top: s(112), right: s(W - 28), bottom: s(156) };
    let change = RECT { left: s(28), top: s(184), right: s(28 + 180), bottom: s(228) };
    let start = RECT { left: s(W - 28 - 150), top: s(184), right: s(W - 28), bottom: s(228) };
    (path, change, start)
}

unsafe fn render() {
    let lk = theme();
    with(|st| {
        let k = st.k;
        let s = |v: i32| (v as f32 * k).round() as i32;
        let (path, change, start) = rects(k);
        let Some(cv) = st.canvas.as_mut() else { return };
        background(cv);
        let rr = |cv: &mut Canvas, r: RECT, rad: f32, fill: Fill, edge: Option<Rgb>| {
            cv.rr(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, rad * k, fill, edge)
        };
        rr(cv, path, 10.0, Fill::Solid(lk.field), Some(lk.field_edge));
        rr(cv, change, 10.0, Fill::Solid(if st.hover == 1 { lk.raised } else { lk.btn }), Some(if st.hover == 1 { lk.accent_text } else { lk.btn_edge }));
        rr(cv, start, 10.0, Fill::HGrad(lk.accent, lk.accent2), if st.hover == 2 { Some(lk.text) } else { None });
        let _ = DrawIconEx(cv.dc, s(28), s(26), st.icon, s(48), s(48), 0, None, DI_NORMAL);
        cv.text(st.f_title, lk.text, RECT { left: s(92), top: s(24), right: s(W - 20), bottom: s(56) }, "Welcome to LeanClip", DT_SINGLELINE);
        cv.text(st.f_body, lk.muted, RECT { left: s(93), top: s(56), right: s(W - 20), bottom: s(80) }, "Where do you want your clips saved?", DT_SINGLELINE);
        let inner = RECT { left: path.left + s(14), right: path.right - s(14), ..path };
        cv.text(st.f_body, lk.text, inner, &st.folder, DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS);
        cv.text(st.f_bold, lk.accent_text, change, "Change folder...", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        cv.text(st.f_bold, lk.on_accent, start, "Start", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        cv.text(st.f_small, lk.muted, RECT { left: s(28), top: s(244), right: s(W - 28), bottom: s(266) }, "You can change this any time in Settings.", DT_SINGLELINE);
    });
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
    let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(h, &mut ps);
            with(|st| {
                if let Some(c) = &st.canvas {
                    let _ = BitBlt(hdc, 0, 0, c.w, c.h, Some(c.dc), 0, 0, SRCCOPY);
                }
            });
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let Some(k) = with(|st| st.k) else { return LRESULT(0) };
            let (_, change, start) = rects(k);
            let hv = if inside(change) { 1 } else if inside(start) { 2 } else { 0 };
            if with(|st| std::mem::replace(&mut st.hover, hv) != hv).unwrap_or(false) {
                render();
                let _ = InvalidateRect(Some(h), None, false);
            }
            let _ = SetCursor(LoadCursorW(None, if hv != 0 { IDC_HAND } else { IDC_ARROW }).ok());
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => LRESULT(1),
        WM_LBUTTONUP => {
            let Some(k) = with(|st| st.k) else { return LRESULT(0) };
            let (_, change, start) = rects(k);
            if inside(change) {
                let cur = with(|st| st.folder.clone()).unwrap_or_default();
                if let Some(f) = crate::settings::pick_folder(Some(h), "Where do you want LeanClip to save your clips?", &cur) {
                    with(|st| st.folder = f);
                    render();
                    let _ = InvalidateRect(Some(h), None, false);
                }
            } else if inside(start) {
                let _ = DestroyWindow(h);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == 0x0D || wp.0 == 0x1B => {
            let _ = DestroyWindow(h); // Enter / Esc: start with the folder shown
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = PostMessageW(None, WM_NULL, WPARAM(0), LPARAM(0)); // wake the loop in ask_folder
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

