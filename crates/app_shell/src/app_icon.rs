//! Procedural supersampled lopsided-star `sloppaint` application icon
//! used for desktop window icons and exported to Android/Linux/Windows assets.

use std::f32::consts::{FRAC_PI_2, TAU};

/// Canonical tilt angle (radians) of the lopsided 5-point sloppaint brand star.
pub const STAR_TILT_RAD: f32 = -0.18;
/// Per-point outer tip radial asymmetry shared between the app icon and UI brand star.
pub const STAR_OUTER_SCALES: [f32; 5] = [1.04, 0.94, 1.00, 0.96, 1.05];
/// Per-valley inner vertex radial asymmetry shared between the app icon and UI brand star.
pub const STAR_INNER_SCALES: [f32; 5] = [0.49, 0.46, 0.48, 0.47, 0.50];

/// Returns the 10 alternating outer/inner polygon vertices of the lopsided 5-point
/// brand star centered at `(cx, cy)` scaled by `base_r`.
#[must_use]
pub fn unit_star_points(cx: f32, cy: f32, base_r: f32) -> [(f32, f32); 10] {
    let mut star = [(0.0f32, 0.0f32); 10];
    for (i, slot) in star.iter_mut().enumerate() {
        let ang = -FRAC_PI_2 + (i as f32) * (TAU / 10.0) + STAR_TILT_RAD;
        let rad = if i % 2 == 0 {
            base_r * STAR_OUTER_SCALES[i / 2]
        } else {
            base_r * STAR_INNER_SCALES[i / 2]
        };
        *slot = (cx + ang.cos() * rad, cy + ang.sin() * rad);
    }
    star
}

/// Renders the lopsided warm-cream 5-point star app icon (`RGBA8` row-major, `size x size`).
#[must_use]
pub fn render_app_icon_rgba(size: u32) -> Vec<u8> {
    let sz = size.max(1) as usize;
    let mut out = vec![0u8; sz * sz * 4];

    // Nudge visual center slightly so the lopsided silhouette feels centered inside badge.
    let star = unit_star_points(0.49, 0.515, 0.37);

    for py in 0..sz {
        for px in 0..sz {
            let mut acc = [0.0f32; 4];
            // 4x4 supersampling for crisp edges at any icon resolution (32px..256px).
            for sy in 0..4 {
                for sx in 0..4 {
                    let fx = (px as f32 + (sx as f32 + 0.5) * 0.25) / sz as f32;
                    let fy = (py as f32 + (sy as f32 + 0.5) * 0.25) / sz as f32;
                    let sample = sample_icon_pixel(fx, fy, &star);
                    acc[0] += sample[0];
                    acc[1] += sample[1];
                    acc[2] += sample[2];
                    acc[3] += sample[3];
                }
            }
            let base = (py * sz + px) * 4;
            out[base] = ((acc[0] / 16.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            out[base + 1] = ((acc[1] / 16.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            out[base + 2] = ((acc[2] / 16.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            out[base + 3] = ((acc[3] / 16.0).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

/// Builds a `64x64` [`winit::window::Icon`] for Linux/Windows/macOS desktop windows.
#[must_use]
pub fn window_icon() -> Option<winit::window::Icon> {
    let size = 64u32;
    let rgba = render_app_icon_rgba(size);
    winit::window::Icon::from_rgba(rgba, size, size).ok()
}

fn sample_icon_pixel(x: f32, y: f32, star: &[(f32, f32); 10]) -> [f32; 4] {
    // Rounded squircle badge alpha mask.
    let bx = (x - 0.5).abs() - 0.34;
    let by = (y - 0.5).abs() - 0.34;
    let corner_dist = bx.max(0.0).hypot(by.max(0.0)) + bx.max(by).min(0.0) - 0.14;
    let badge_alpha = (1.0 - smoothstep(-0.012, 0.012, corner_dist)).clamp(0.0, 1.0);
    if badge_alpha <= 0.001 {
        return [0.0; 4];
    }

    // Deep indigo-navy radial gradient backdrop matching app theme & uploaded reference.
    let dist_center = (x - 0.49).hypot(y - 0.51);
    let bg_t = (1.0 - dist_center * 1.45).clamp(0.0, 1.0);
    let mut r = 0.045 + 0.065 * bg_t;
    let mut g = 0.055 + 0.080 * bg_t;
    let mut b = 0.135 + 0.145 * bg_t;

    // Soft dark halo immediately behind the star silhouette.
    let star_dist = signed_dist_polygon(x, y, star);
    if star_dist < 0.095 {
        let halo = (1.0 - (star_dist.max(0.0) / 0.095)).powf(2.0) * 0.65;
        r *= 1.0 - halo;
        g *= 1.0 - halo;
        b *= 1.0 - halo;
    }

    // Warm cream -> amber gold fill inside the slightly rounded star edge.
    let fill = 1.0 - smoothstep(-0.016, 0.010, star_dist);
    if fill > 0.0 {
        let radial = (dist_center / 0.36).clamp(0.0, 1.0);
        let sr = 0.99 - radial * 0.09;
        let sg = 0.91 - radial * 0.19;
        let sb = 0.62 - radial * 0.25;
        r = r * (1.0 - fill) + sr * fill;
        g = g * (1.0 - fill) + sg * fill;
        b = b * (1.0 - fill) + sb * fill;
    }

    [r, g, b, badge_alpha]
}

fn signed_dist_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let mut inside = false;
    let mut min_d2 = f32::INFINITY;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = poly[j];
        let (bx, by) = poly[i];
        if ((ay > py) != (by > py)) && (px < (bx - ax) * (py - ay) / (by - ay + 1e-12) + ax) {
            inside = !inside;
        }
        let ex = bx - ax;
        let ey = by - ay;
        let len2 = (ex * ex + ey * ey).max(1e-12);
        let t = (((px - ax) * ex + (py - ay) * ey) / len2).clamp(0.0, 1.0);
        let dx = px - (ax + ex * t);
        let dy = py - (ay + ey * t);
        min_d2 = min_d2.min(dx * dx + dy * dy);
        j = i;
    }
    let d = min_d2.sqrt();
    if inside { -d } else { d }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lopsided_star_icon_renders_valid_rgba() {
        let sz = 64u32;
        let rgba = render_app_icon_rgba(sz);
        assert_eq!(rgba.len(), (sz * sz * 4) as usize);
        // Center pixel sits on warm cream star.
        let mid = ((32 * 64 + 31) * 4) as usize;
        assert!(rgba[mid] > 220 && rgba[mid + 1] > 185 && rgba[mid + 3] == 255);
        // Corner pixel outside squircle badge is transparent.
        assert_eq!(rgba[3], 0);
        assert!(window_icon().is_some());
    }

    #[test]
    #[ignore = "asset generator invoked explicitly to update static PNG/ICO icons"]
    fn export_platform_icons_to_disk() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mipmaps = [
            ("mipmap-mdpi", 48u32),
            ("mipmap-hdpi", 72u32),
            ("mipmap-xhdpi", 96u32),
            ("mipmap-xxhdpi", 144u32),
            ("mipmap-xxxhdpi", 192u32),
        ];
        for (dir, sz) in mipmaps {
            let out_dir = root.join("android/res").join(dir);
            std::fs::create_dir_all(&out_dir).unwrap();
            let rgba = render_app_icon_rgba(sz);
            let png = anim_timeline::encode_rgba8_png(sz, sz, &rgba).unwrap();
            std::fs::write(out_dir.join("ic_launcher.png"), png).unwrap();
        }
        let icon256 = render_app_icon_rgba(256);
        let png256 = anim_timeline::encode_rgba8_png(256, 256, &icon256).unwrap();
        std::fs::write(root.join("packaging/sloppaint.png"), png256).unwrap();

        // Single-entry PNG-compressed Vista+ .ico (256x256) for Windows bundles.
        let png_ico = std::fs::read(root.join("packaging/sloppaint.png")).unwrap();
        let mut ico = Vec::with_capacity(22 + png_ico.len());
        ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
        ico.push(0); // 256px width
        ico.push(0); // 256px height
        ico.push(0); // color count
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
        ico.extend_from_slice(&(png_ico.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes()); // image offset
        ico.extend_from_slice(&png_ico);
        std::fs::write(root.join("packaging/sloppaint.ico"), ico).unwrap();
    }
}
