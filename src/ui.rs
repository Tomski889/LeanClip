//! Shared drawing helpers and the four looks for the settings, clips and viewer windows.

use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;

// ------------------------------------------------------------------ palette
pub(crate) type Rgb = (u8, u8, u8);

/// The three looks: Midnight (violet, side menu), Arcade (orange, one screen)
/// and Daylight (light, tabs). Used by the settings, clips and viewer windows.
#[derive(Clone, Copy)]
pub(crate) struct Theme {
    /// Saved as `theme=` in settings.ini.
    pub name: &'static str,
    pub sidebar: bool,
    /// Daylight: pages picked from tabs along the top.
    pub tabs: bool,
    /// Light window: light title bar and plain (not dark) combo boxes.
    pub light: bool,
    pub bg: Rgb,
    pub side: Rgb,
    pub card: Rgb,
    pub card_edge: Rgb,
    pub field: Rgb,
    pub field_edge: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub accent2: Rgb,
    /// Accent for text and small marks on dark surfaces (readable contrast).
    pub accent_text: Rgb,
    pub on_accent: Rgb,
    pub warn: Rgb,
    pub btn: Rgb,
    pub btn_edge: Rgb,
    /// Cards inside cards, the noise panel.
    pub raised: Rgb,
    /// Background of the warning bar.
    pub warn_bg: Rgb,
    /// Microphone faders (Arcade).
    pub mic: Rgb,
    pub off: Rgb,
    pub knob_off: Rgb,
    pub sel: Rgb,
    pub nav_text: Rgb,
    pub rec: Rgb,
    pub radius: f32,
    pub small_radius: f32,
    pub face: &'static str,
    pub mono: &'static str,
}

pub(crate) const MIDNIGHT: Theme = Theme {
    name: "midnight",
    sidebar: true,
    tabs: false,
    light: false,
    bg: (11, 11, 18),
    side: (16, 16, 26),
    card: (20, 20, 31),
    card_edge: (36, 36, 58),
    field: (11, 11, 18),
    field_edge: (46, 46, 72),
    text: (236, 236, 244),
    muted: (154, 154, 179),
    accent: (124, 58, 237),
    accent2: (147, 97, 250),
    accent_text: (175, 150, 255),
    on_accent: (255, 255, 255),
    warn: (252, 211, 77),
    btn: (22, 22, 35),
    btn_edge: (52, 52, 79),
    raised: (24, 24, 38),
    warn_bg: (44, 36, 16),
    mic: (124, 58, 237),
    off: (38, 38, 58),
    knob_off: (154, 154, 179),
    sel: (34, 29, 60),
    nav_text: (184, 184, 204),
    rec: (244, 63, 94),
    radius: 16.0,
    small_radius: 10.0,
    face: "Segoe UI",
    mono: "Segoe UI",
};

pub(crate) const ARCADE: Theme = Theme {
    name: "arcade",
    sidebar: false,
    tabs: false,
    light: false,
    bg: (14, 15, 17),
    side: (14, 15, 17),
    card: (23, 24, 27),
    card_edge: (38, 39, 44),
    field: (17, 18, 21),
    field_edge: (58, 60, 68),
    text: (231, 231, 234),
    muted: (161, 161, 170),
    accent: (255, 122, 26),
    accent2: (255, 154, 60),
    accent_text: (255, 140, 60),
    on_accent: (17, 17, 17),
    warn: (253, 186, 116),
    btn: (23, 24, 27),
    btn_edge: (58, 60, 68),
    raised: (28, 29, 33),
    warn_bg: (52, 30, 12),
    mic: (34, 197, 94),
    off: (34, 36, 42),
    knob_off: (161, 161, 170),
    sel: (48, 30, 14),
    nav_text: (161, 161, 170),
    rec: (239, 68, 68),
    radius: 8.0,
    small_radius: 6.0,
    face: "Bahnschrift",
    mono: "Consolas",
};

pub(crate) const DAYLIGHT: Theme = Theme {
    name: "daylight",
    sidebar: false,
    tabs: true,
    light: true,
    bg: (244, 245, 247),
    side: (255, 255, 255),
    card: (255, 255, 255),
    card_edge: (229, 231, 235),
    field: (255, 255, 255),
    field_edge: (209, 213, 219),
    text: (17, 24, 39),
    muted: (75, 85, 99),
    accent: (37, 99, 235),
    accent2: (59, 130, 246),
    accent_text: (29, 78, 216),
    on_accent: (255, 255, 255),
    warn: (180, 83, 9),
    btn: (255, 255, 255),
    btn_edge: (209, 213, 219),
    raised: (249, 250, 251),
    warn_bg: (255, 247, 237),
    mic: (37, 99, 235),
    off: (229, 231, 235),
    knob_off: (255, 255, 255),
    sel: (239, 246, 255),
    nav_text: (75, 85, 99),
    rec: (16, 185, 129),
    radius: 14.0,
    small_radius: 10.0,
    face: "Segoe UI",
    mono: "Segoe UI",
};

/// The first look LeanClip had: navy with a teal glow, everything on one screen.
pub(crate) const ORIGINAL: Theme = Theme {
    name: "original",
    sidebar: false,
    tabs: false,
    light: false,
    bg: (11, 17, 24),
    side: (11, 17, 24),
    card: (20, 28, 36),
    card_edge: (34, 46, 58),
    field: (13, 20, 27),
    field_edge: (44, 58, 72),
    text: (236, 242, 247),
    muted: (138, 155, 172),
    accent: (78, 240, 216),
    accent2: (28, 192, 208),
    accent_text: (47, 214, 196),
    on_accent: (6, 34, 38),
    warn: (246, 170, 52),
    btn: (25, 36, 46),
    btn_edge: (46, 64, 80),
    raised: (24, 35, 44),
    warn_bg: (40, 32, 16),
    mic: (78, 240, 216),
    off: (40, 53, 67),
    knob_off: (160, 175, 190),
    sel: (16, 52, 56),
    nav_text: (138, 155, 172),
    rec: (244, 63, 94),
    radius: 13.0,
    small_radius: 10.0,
    face: "Segoe UI",
    mono: "Consolas",
};

/// The looks, in the order the Look list shows them.
pub(crate) const THEMES: [Theme; 4] = [MIDNIGHT, ARCADE, DAYLIGHT, ORIGINAL];
pub(crate) const LOOKS: [&str; 4] = ["Midnight", "Arcade", "Daylight", "Original"];

impl Theme {
    /// Arcade's own touches: keycaps, mono text, upper-case card titles.
    pub(crate) fn arcade(&self) -> bool {
        self.name == "arcade"
    }
    /// Midnight and Daylight show one page at a time; Arcade shows everything.
    pub(crate) fn paged(&self) -> bool {
        self.sidebar || self.tabs
    }
}

/// The look picked in settings (index into THEMES); the clips and viewer windows use it.
static LOOK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub(crate) fn set_theme(name: &str) {
    let i = THEMES.iter().position(|t| t.name == name).unwrap_or(0);
    LOOK.store(i as u8, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn theme() -> Theme {
    THEMES[LOOK.load(std::sync::atomic::Ordering::Relaxed) as usize % THEMES.len()]
}

pub(crate) fn cref(c: Rgb) -> COLORREF {
    COLORREF(c.0 as u32 | (c.1 as u32) << 8 | (c.2 as u32) << 16)
}

// ------------------------------------------------------------------ pixels

pub(crate) enum Fill {
    Solid(Rgb),
    HGrad(Rgb, Rgb),
}

pub(crate) fn f3(c: Rgb) -> (f32, f32, f32) {
    (c.0 as f32, c.1 as f32, c.2 as f32)
}

#[inline]
pub(crate) fn blend(dst: u32, c: (f32, f32, f32), a: f32) -> u32 {
    let (dr, dg, db) = (((dst >> 16) & 255) as f32, ((dst >> 8) & 255) as f32, (dst & 255) as f32);
    let r = dr + (c.0 - dr) * a;
    let g = dg + (c.1 - dg) * a;
    let b = db + (c.2 - db) * a;
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// Anti-aliased rounded rectangle (optionally with a 1 px border) into a BGRA buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rrect(px: &mut [u32], pw: i32, ph: i32, x0: f32, y0: f32, w: f32, h: f32, r: f32, fill: &Fill, border: Option<Rgb>) {
    let r = r.min(w / 2.0).min(h / 2.0);
    let (cx, cy) = (x0 + w / 2.0, y0 + h / 2.0);
    let ys = (y0.floor() as i32).max(0);
    let ye = ((y0 + h).ceil() as i32).min(ph);
    let xs = (x0.floor() as i32).max(0);
    let xe = ((x0 + w).ceil() as i32).min(pw);
    for y in ys..ye {
        for x in xs..xe {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let qx = (fx - cx).abs() - (w / 2.0 - r);
            let qy = (fy - cy).abs() - (h / 2.0 - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let mut c = match fill {
                Fill::Solid(c) => f3(*c),
                Fill::HGrad(a, b) => {
                    let t = ((fx - x0) / w).clamp(0.0, 1.0);
                    let (a, b) = (f3(*a), f3(*b));
                    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
                }
            };
            if let Some(bc) = border {
                let inner = (0.5 - (d + 1.0)).clamp(0.0, 1.0);
                let edge = ((cov - inner) / cov).clamp(0.0, 1.0);
                let bc = f3(bc);
                c = (c.0 + (bc.0 - c.0) * edge, c.1 + (bc.1 - c.1) * edge, c.2 + (bc.2 - c.2) * edge);
            }
            let i = (y * pw + x) as usize;
            px[i] = blend(px[i], c, cov);
        }
    }
}

/// An off-screen 32-bit DIB with its own DC.
pub(crate) struct Canvas {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub px: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub(crate) unsafe fn new(w: i32, h: i32) -> Option<Canvas> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bmp.into());
        SetBkMode(dc, TRANSPARENT);
        Some(Canvas { dc, bmp, old, px: bits as *mut u32, w, h })
    }
    pub(crate) fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.px, (self.w * self.h) as usize) }
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rr(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill, border: Option<Rgb>) {
        let (pw, ph) = (self.w, self.h);
        rrect(self.pixels(), pw, ph, x, y, w, h, r, &fill, border);
    }
    pub(crate) unsafe fn text(&self, font: HFONT, color: Rgb, r: RECT, s: &str, flags: DRAW_TEXT_FORMAT) {
        // An empty Vec has a dangling pointer, and DrawTextW (with DT_WORDBREAK)
        // reads it and crashes; there is nothing to draw anyway.
        if s.is_empty() {
            return;
        }
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let mut rc = r;
        SelectObject(self.dc, font.into());
        SetTextColor(self.dc, cref(color));
        DrawTextW(self.dc, &mut w, &mut rc, flags | DT_NOPREFIX);
    }
    pub(crate) unsafe fn text_width(&self, font: HFONT, s: &str) -> i32 {
        let w: Vec<u16> = s.encode_utf16().collect();
        SelectObject(self.dc, font.into());
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(self.dc, &w, &mut sz);
        sz.cx
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

/// Navy background with a soft teal glow from the top-left corner.
pub(crate) fn background(cv: &mut Canvas) {
    paint_bg(cv, &theme());
}

/// The look's background; Original adds its teal glow in the top-left corner.
pub(crate) fn paint_bg(cv: &mut Canvas, th: &Theme) {
    let (w, h) = (cv.w, cv.h);
    if th.name != "original" {
        cv.rr(0.0, 0.0, w as f32, h as f32, 0.0, Fill::Solid(th.bg), None);
        return;
    }
    let px = cv.pixels();
    let (gx, gy, rad) = (-0.04 * w as f32, -0.10 * h as f32, 0.62 * w as f32);
    let (bg, gl) = (f3(th.bg), f3((16, 104, 98)));
    for y in 0..h {
        for x in 0..w {
            let d = (x as f32 - gx).hypot(y as f32 - gy) / rad;
            let g = (-d * d * 1.6).exp() * 0.62;
            px[(y * w + x) as usize] = blend(0, (bg.0 + (gl.0 - bg.0) * g, bg.1 + (gl.1 - bg.1) * g, bg.2 + (gl.2 - bg.2) * g), 1.0);
        }
    }
}

/// Approximate signed distance to a convex polygon (clockwise on screen).
pub(crate) fn sd_poly(x: f32, y: f32, p: &[(f32, f32)]) -> f32 {
    let mut d = f32::MIN;
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let len = ex.hypot(ey);
        d = d.max(((x - a.0) * ey - (y - a.1) * ex) / len);
    }
    d
}

/// Signed distance to a rounded rectangle.
pub(crate) fn sd_rrect(x: f32, y: f32, x0: f32, y0: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w / 2.0).min(h / 2.0);
    let qx = (x - (x0 + w / 2.0)).abs() - (w / 2.0 - r);
    let qy = (y - (y0 + h / 2.0)).abs() - (h / 2.0 - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// A font from the system message font at `px` (96-dpi pixels) scaled by `k`.
pub(crate) unsafe fn font(px: i32, weight: i32, k: f32) -> HFONT {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
    let _ = SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, Some(&mut ncm as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let mut lf = ncm.lfMessageFont;
    lf.lfHeight = -((px as f32 * k).round() as i32);
    lf.lfWeight = weight;
    lf.lfQuality = CLEARTYPE_QUALITY;
    lf.lfFaceName = [0; 32];
    for (i, c) in theme().face.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = c;
    }
    CreateFontIndirectW(&lf)
}
