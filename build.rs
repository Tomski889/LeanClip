// Build script:
//  1. embeds app.manifest (common controls v6 + per-monitor DPI),
//  2. draws the app icon and links it in as a .res file (no rc.exe needed).
use std::io::Write;
use std::path::Path;

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let manifest = Path::new(&dir).join("app.manifest");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");

    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&out, icon_res()).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// Signed distance to a rounded square centred at (c, c) with half-size h and radius r.
fn sd_rrect(x: f32, y: f32, c: f32, h: f32, r: f32) -> f32 {
    let qx = (x - c).abs() - (h - r);
    let qy = (y - c).abs() - (h - r);
    (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r
}

/// Signed distance to an axis-aligned box centred at (cx, cy) with half-sizes (hx, hy).
fn sd_box(x: f32, y: f32, cx: f32, cy: f32, hx: f32, hy: f32) -> f32 {
    let qx = (x - cx).abs() - hx;
    let qy = (y - cy).abs() - hy;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)
}

/// Approximate signed distance to a convex polygon (clockwise points).
fn sd_poly(x: f32, y: f32, p: &[(f32, f32)]) -> f32 {
    let mut d = f32::MIN;
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let len = ex.hypot(ey);
        // outward normal for clockwise-on-screen order (y down)
        let (nx, ny) = (ey / len, -ex / len);
        d = d.max((x - a.0) * nx + (y - a.1) * ny);
    }
    d
}

/// LeanClip icon: dark slate tile, cyan play triangle inside four
/// viewfinder corners ("clip what's on screen"). Straight BGRA, top-down.
fn draw(size: u32) -> Vec<[u8; 4]> {
    let s = size as f32;
    let aa = 1.0f32.max(s / 64.0) * 0.75; // softer edges on big sizes
    let mut px = vec![[0u8; 4]; (size * size) as usize];
    let c = s / 2.0;
    // Play triangle, nudged right so it looks centred.
    let tri = [(s * 0.39, s * 0.31), (s * 0.70, s * 0.50), (s * 0.39, s * 0.69)];
    let tri_r = s * 0.035;
    // Viewfinder corners: L shapes, skipped on tiny sizes where they'd blur.
    let corners = size >= 24;
    let (inset, arm, th) = (s * 0.17, s * 0.15, (s * 0.045).max(1.0));
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = sd_rrect(fx, fy, c, s * 0.47, s * 0.22);
            let cov = (0.5 - d / aa).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            // Tile: #141c24 with a faint teal tint in the top-left, thin teal edge.
            let t = ((fx + fy) / (2.0 * s)).clamp(0.0, 1.0);
            let mut col = [20.0 + 6.0 * (1.0 - t), 28.0 + 40.0 * (1.0 - t), 36.0 + 34.0 * (1.0 - t)];
            let edge = (0.5 - ((d + s * 0.02).abs() - s * 0.012) / aa).clamp(0.0, 1.0) * 0.6;
            let mix = |col: &mut [f32; 3], c: [f32; 3], a: f32| {
                for i in 0..3 {
                    col[i] = col[i] * (1.0 - a) + c[i] * a;
                }
            };
            mix(&mut col, [47.0, 214.0, 196.0], edge);
            if corners {
                let (lo, hi) = (inset, s - inset);
                let mut dc = f32::MAX;
                for (cx, sx) in [(lo, 1.0f32), (hi, -1.0)] {
                    for (cy, sy) in [(lo, 1.0f32), (hi, -1.0)] {
                        dc = dc.min(sd_box(fx, fy, cx + sx * arm / 2.0, cy + sy * th / 2.0, arm / 2.0, th / 2.0));
                        dc = dc.min(sd_box(fx, fy, cx + sx * th / 2.0, cy + sy * arm / 2.0, th / 2.0, arm / 2.0));
                    }
                }
                let a = (0.5 - dc / aa).clamp(0.0, 1.0) * 0.85;
                mix(&mut col, [200.0, 225.0, 232.0], a);
            }
            // Triangle: cyan -> teal gradient (#4ef0d8 -> #1cc0d0).
            let dt = sd_poly(fx, fy, &tri) - tri_r;
            let a = (0.5 - dt / aa).clamp(0.0, 1.0);
            let g = ((fy - s * 0.31) / (s * 0.38)).clamp(0.0, 1.0);
            mix(&mut col, [78.0 - 50.0 * g, 240.0 - 48.0 * g, 216.0 - 8.0 * g], a);
            px[(y * size + x) as usize] = [col[2] as u8, col[1] as u8, col[0] as u8, (cov * 255.0) as u8];
        }
    }
    px
}

/// One RT_ICON payload: BITMAPINFOHEADER + bottom-up 32bpp pixels + 1bpp AND mask.
fn icon_image(size: u32) -> Vec<u8> {
    let px = draw(size);
    let mut v = Vec::new();
    for x in [40u32, size, size * 2] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    for _ in 0..6 {
        v.extend_from_slice(&0u32.to_le_bytes());
    }
    for y in (0..size).rev() {
        for x in 0..size {
            v.extend_from_slice(&px[(y * size + x) as usize]);
        }
    }
    let row = size.div_ceil(32) * 4;
    v.resize(v.len() + (row * size) as usize, 0);
    v
}

fn res_entry(out: &mut Vec<u8>, ty: u16, id: u16, flags: u16, data: &[u8]) {
    out.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
    out.write_all(&32u32.to_le_bytes()).unwrap();
    out.write_all(&[0xff, 0xff]).unwrap();
    out.write_all(&ty.to_le_bytes()).unwrap();
    out.write_all(&[0xff, 0xff]).unwrap();
    out.write_all(&id.to_le_bytes()).unwrap();
    out.write_all(&0u32.to_le_bytes()).unwrap(); // DataVersion
    out.write_all(&flags.to_le_bytes()).unwrap();
    out.write_all(&(if ty == 0 { 0u16 } else { 0x0409 }).to_le_bytes()).unwrap(); // en-US
    out.write_all(&0u32.to_le_bytes()).unwrap(); // Version
    out.write_all(&0u32.to_le_bytes()).unwrap(); // Characteristics
    out.write_all(data).unwrap();
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn icon_res() -> Vec<u8> {
    let sizes = [16u32, 20, 24, 32, 40, 48, 64, 96, 128];
    let mut out = Vec::new();
    // Empty header that starts every .res file.
    res_entry(&mut out, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    for (i, &s) in sizes.iter().enumerate() {
        let img = icon_image(s);
        let id = i as u16 + 1;
        res_entry(&mut out, 3, id, 0x1010, &img); // RT_ICON
        group.extend_from_slice(&[s as u8, s as u8, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&32u16.to_le_bytes());
        group.extend_from_slice(&(img.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    res_entry(&mut out, 14, 1, 0x1030, &group); // RT_GROUP_ICON, id 1
    out
}
