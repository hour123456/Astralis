//! Procedural Astralis Aero Aurora wallpaper renderer (100% pure integer / fixed-point math).
//!
//! Renders rich deep midnight-azure skies, sweeping luminous cyan-teal diagonal aurora curtains,
//! subtle Windows Vista/7 glass light ribbons, and delicate starlight speckles.

use alloc::vec;
use astralis_abi::AeroThemeColor;
use astralis_font::blend_argb;

use crate::canvas::{argb, Canvas};

/// Quarter-wave sine lookup table: `round(sin(pi * i / 128) * 1024)` for `i in 0..=64`.
const QUARTER_SIN: [i16; 65] = [
    0, 25, 50, 75, 100, 125, 150, 175, 200, 224, 249, 273, 297, 321, 345, 369, 392, 415, 438, 460,
    483, 505, 526, 548, 569, 590, 610, 630, 650, 669, 688, 706, 724, 742, 759, 775, 792, 807, 822,
    837, 851, 865, 878, 891, 903, 915, 926, 936, 946, 955, 964, 972, 980, 987, 993, 999, 1004,
    1009, 1013, 1016, 1019, 1021, 1023, 1024, 1024,
];

/// Fixed-point sine returning `[-1024, +1024]` for angle `a` where `256` = full circle `2*pi`.
#[inline]
const fn sin256(a: i32) -> i32 {
    let idx = (a & 255) as usize;
    if idx <= 64 {
        QUARTER_SIN[idx] as i32
    } else if idx <= 128 {
        QUARTER_SIN[128 - idx] as i32
    } else if idx <= 192 {
        -(QUARTER_SIN[idx - 128] as i32)
    } else {
        -(QUARTER_SIN[256 - idx] as i32)
    }
}

/// Smoothly interpolated fixed-point sine returning `[-1024, +1024]` for `angle1024` where `1024` = `2*pi`.
#[inline]
const fn sin1024(angle: i32) -> i32 {
    let a = angle & 1023;
    let idx = a >> 2;
    let frac = a & 3;
    let s0 = sin256(idx);
    if frac == 0 {
        return s0;
    }
    let s1 = sin256(idx + 1);
    s0 + (((s1 - s0) * frac) >> 2)
}

#[derive(Clone, Copy)]
struct AuroraThemeColors {
    sky_top: [i32; 3],
    sky_mid: [i32; 3],
    sky_bot: [i32; 3],
    curtain_a: [i32; 3],
    curtain_b: [i32; 3],
    curtain_c: [i32; 3],
    ribbon: [i32; 3],
}

const fn theme_aurora_colors(theme: AeroThemeColor) -> AuroraThemeColors {
    match theme {
        AeroThemeColor::Sky => AuroraThemeColors {
            sky_top: [4, 15, 38],
            sky_mid: [8, 42, 86],
            sky_bot: [12, 68, 118],
            curtain_a: [38, 210, 248],
            curtain_b: [36, 232, 186],
            curtain_c: [88, 148, 255],
            ribbon: [185, 235, 255],
        },
        AeroThemeColor::Frost => AuroraThemeColors {
            sky_top: [10, 24, 48],
            sky_mid: [22, 62, 104],
            sky_bot: [40, 96, 144],
            curtain_a: [130, 224, 255],
            curtain_b: [175, 242, 255],
            curtain_c: [110, 178, 240],
            ribbon: [225, 245, 255],
        },
        AeroThemeColor::Aurora => AuroraThemeColors {
            sky_top: [4, 16, 32],
            sky_mid: [6, 52, 72],
            sky_bot: [10, 82, 98],
            curtain_a: [24, 236, 206],
            curtain_b: [74, 222, 255],
            curtain_c: [112, 132, 255],
            ribbon: [180, 255, 244],
        },
        AeroThemeColor::Graphite => AuroraThemeColors {
            sky_top: [10, 14, 24],
            sky_mid: [24, 34, 52],
            sky_bot: [42, 58, 78],
            curtain_a: [98, 168, 214],
            curtain_b: [76, 194, 206],
            curtain_c: [136, 154, 186],
            ribbon: [204, 224, 244],
        },
        AeroThemeColor::Emerald => AuroraThemeColors {
            sky_top: [4, 22, 22],
            sky_mid: [10, 62, 54],
            sky_bot: [16, 94, 74],
            curtain_a: [44, 236, 148],
            curtain_b: [76, 244, 210],
            curtain_c: [48, 176, 214],
            ribbon: [195, 255, 228],
        },
        AeroThemeColor::Ruby => AuroraThemeColors {
            sky_top: [20, 8, 28],
            sky_mid: [62, 20, 52],
            sky_bot: [96, 34, 62],
            curtain_a: [244, 88, 126],
            curtain_b: [255, 148, 118],
            curtain_c: [148, 96, 232],
            ribbon: [255, 212, 224],
        },
    }
}

/// Renders the procedural **Astralis Aero Aurora** wallpaper (`0xFFRRGGBB`) directly into `buf`
/// for resolution `w x h` harmonized with `theme`.
///
/// Uses 100% pure integer / fixed-point math with per-column precomputed wave curves for high speed
/// even under QEMU TCG software emulation.
pub fn render_aurora_wallpaper(buf: &mut [u32], w: u32, h: u32, theme: AeroThemeColor) {
    if w == 0 || h == 0 || buf.is_empty() {
        return;
    }
    let width = w as usize;
    let height = h as usize;
    let colors = theme_aurora_colors(theme);

    // Precompute per-column wave crests (in normalized 0..1024 vertical coordinates) and shimmer.
    let mut wave_a = vec![0i32; width];
    let mut wave_b = vec![0i32; width];
    let mut wave_c = vec![0i32; width];
    let mut shimmer_a = vec![0i32; width];
    let mut shimmer_b = vec![0i32; width];
    let mut ribbon_1 = vec![0i32; width];
    let mut ribbon_2 = vec![0i32; width];

    for x in 0..width {
        let u = ((x as i64 * 1024) / (width as i64)) as i32; // 0..1024

        // Curtain A: sweeping diagonal primary cyan-teal aurora crest from lower-left to upper-right.
        let s1 = sin1024(u + 140);
        let s2 = sin1024(u * 2 + 420);
        wave_a[x] = 740 - (u * 460) / 1024 + (s1 * 76) / 1024 + (s2 * 26) / 1024;
        // Gentle vertical aurora ray shimmer along the curtain.
        let ray_a = sin1024(u * 7 + 90) + sin1024(u * 13 + 330) / 2;
        shimmer_a[x] = 195 + (ray_a * 55) / 1536; // ~140..250

        // Curtain B: lower overlapping luminous emerald-aqua sweep.
        let s3 = sin1024(u + 620);
        let s4 = sin1024(u * 3 + 110);
        wave_b[x] = 875 - (u * 430) / 1024 + (s3 * 64) / 1024 + (s4 * 20) / 1024;
        let ray_b = sin1024(u * 9 + 510);
        shimmer_b[x] = 180 + (ray_b * 64) / 1024;

        // Curtain C: high celestial upper-sky aurora arc.
        let s5 = sin1024(u * 2 + 810);
        wave_c[x] = 380 - (u * 240) / 1024 + (s5 * 58) / 1024;

        // Iconic Windows Vista smooth diagonal glass light ribbons.
        ribbon_1[x] = 620 - (u * 520) / 1024 + (sin1024(u + 260) * 44) / 1024;
        ribbon_2[x] = 950 - (u * 610) / 1024 + (sin1024(u + 780) * 38) / 1024;
    }

    let max_rows = (buf.len() / width).min(height);

    for y in 0..max_rows {
        let v = ((y as i64 * 1024) / (height as i64)) as i32; // 0..1024

        // Base 3-stop vertical sky gradient (zenith -> mid -> deep horizon).
        let (base_r, base_g, base_b) = if v < 512 {
            let t = v * 2; // 0..1024
            (
                colors.sky_top[0] + ((colors.sky_mid[0] - colors.sky_top[0]) * t) / 1024,
                colors.sky_top[1] + ((colors.sky_mid[1] - colors.sky_top[1]) * t) / 1024,
                colors.sky_top[2] + ((colors.sky_mid[2] - colors.sky_top[2]) * t) / 1024,
            )
        } else {
            let t = (v - 512) * 2; // 0..1024
            (
                colors.sky_mid[0] + ((colors.sky_bot[0] - colors.sky_mid[0]) * t) / 1024,
                colors.sky_mid[1] + ((colors.sky_bot[1] - colors.sky_mid[1]) * t) / 1024,
                colors.sky_mid[2] + ((colors.sky_bot[2] - colors.sky_mid[2]) * t) / 1024,
            )
        };

        let row_base = y * width;
        let row = &mut buf[row_base..row_base + width];

        // Vertical factor for horizon radial warmth centered around v = 740.
        let dv_glow = (v - 740).abs();

        for (x, pixel) in row.iter_mut().enumerate() {
            let u = ((x as i32) * 1024) / (width as i32);

            let mut r = base_r;
            let mut g = base_g;
            let mut b = base_b;

            // Subtle lower-left / center horizon radial glow.
            let du_glow = (u - 380).abs();
            let dist_glow = du_glow + dv_glow;
            if dist_glow < 560 {
                let gw = 560 - dist_glow;
                let g_int = (gw * gw) / 4800; // smooth quadratic boost ~0..65
                r += (colors.curtain_a[0] * g_int) >> 9;
                g += (colors.curtain_a[1] * g_int) >> 9;
                b += (colors.curtain_a[2] * g_int) >> 9;
            }

            // Aurora Curtain A: crisp luminous lower edge, feathery upward veil.
            let dy_a = v - wave_a[x];
            let int_a = if dy_a <= 0 && dy_a > -290 {
                // Upward veil fade (0 at -290, peaking at crest 0)
                let t = 290 + dy_a; // 0..290
                (t * t * shimmer_a[x]) / (290 * 290)
            } else if dy_a > 0 && dy_a < 70 {
                // Tight glowing lower rim
                let t = 70 - dy_a;
                (t * t * shimmer_a[x]) / (70 * 70)
            } else {
                0
            };
            if int_a > 0 {
                let w_a = (int_a * 165) >> 8;
                r += (colors.curtain_a[0] * w_a) >> 8;
                g += (colors.curtain_a[1] * w_a) >> 8;
                b += (colors.curtain_a[2] * w_a) >> 8;
            }

            // Aurora Curtain B: secondary overlapping emerald-aqua sweep.
            let dy_b = v - wave_b[x];
            let int_b = if dy_b <= 0 && dy_b > -250 {
                let t = 250 + dy_b;
                (t * t * shimmer_b[x]) / (250 * 250)
            } else if dy_b > 0 && dy_b < 58 {
                let t = 58 - dy_b;
                (t * t * shimmer_b[x]) / (58 * 58)
            } else {
                0
            };
            if int_b > 0 {
                let w_b = (int_b * 135) >> 8;
                r += (colors.curtain_b[0] * w_b) >> 8;
                g += (colors.curtain_b[1] * w_b) >> 8;
                b += (colors.curtain_b[2] * w_b) >> 8;
            }

            // Aurora Curtain C: soft high upper-sky nebula ribbon.
            let dy_c = (v - wave_c[x]).abs();
            if dy_c < 170 {
                let t = 170 - dy_c;
                let w_c = (t * t) / 360; // ~0..80
                r += (colors.curtain_c[0] * w_c) >> 8;
                g += (colors.curtain_c[1] * w_c) >> 8;
                b += (colors.curtain_c[2] * w_c) >> 8;
            }

            // Windows Vista-style diagonal glass light ribbons (sharp edge + soft sheen).
            let dr1 = v - ribbon_1[x];
            if (0..120).contains(&dr1) {
                let fade = 120 - dr1;
                let w1 = if dr1 < 6 {
                    // Crisp specular glass edge highlight
                    42
                } else {
                    (fade * 28) / 120
                };
                r += (colors.ribbon[0] * w1) >> 8;
                g += (colors.ribbon[1] * w1) >> 8;
                b += (colors.ribbon[2] * w1) >> 8;
            }

            let dr2 = v - ribbon_2[x];
            if (0..96).contains(&dr2) {
                let fade = 96 - dr2;
                let w2 = if dr2 < 4 { 32 } else { (fade * 20) / 96 };
                r += (colors.ribbon[0] * w2) >> 8;
                g += (colors.ribbon[1] * w2) >> 8;
                b += (colors.ribbon[2] * w2) >> 8;
            }

            // Subtle dark vignette at very top/bottom corners for desktop icon contrast.
            let corner_dim = if v < 90 { (90 - v) / 6 } else { 0 };
            let cr = (r - corner_dim).clamp(0, 255) as u32;
            let cg = (g - corner_dim).clamp(0, 255) as u32;
            let cb = (b - corner_dim).clamp(0, 255) as u32;
            *pixel = 0xFF00_0000 | (cr << 16) | (cg << 8) | cb;
        }
    }

    // Layer 4: Delicate celestial starlight speckles in the upper sky (fast deterministic pass).
    let mut seed: u32 = 0xA574_A115u32 ^ ((theme as u32).wrapping_mul(0x9E37_79B9));
    let next_u32 = |s: &mut u32| -> u32 {
        let mut x = *s;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *s = x;
        x
    };

    let star_count = ((width * max_rows) / 4200).clamp(40, 260);
    let max_star_y = ((max_rows * 68) / 100).max(1);

    for i in 0..star_count {
        let sx = (next_u32(&mut seed) as usize) % width;
        // Bias stars softly toward the darker upper sky using min of two samples.
        let sy_a = (next_u32(&mut seed) as usize) % max_star_y;
        let sy_b = (next_u32(&mut seed) as usize) % max_star_y;
        let sy = sy_a.min(sy_b);
        let bright = 95 + (next_u32(&mut seed) % 155) as u8;
        let tint_sel = next_u32(&mut seed) & 3;
        let star_col = match tint_sel {
            0 => argb(bright, 210, 238, 255), // ice-blue star
            1 => argb(bright, 255, 246, 224), // warm gold-white star
            _ => argb(bright, 242, 248, 255), // crisp pure starlight
        };

        let idx = sy * width + sx;
        if idx < buf.len() {
            buf[idx] = blend_argb(buf[idx], star_col, 255);
        }

        // Every ~12th star gets a delicate 4-point celestial cross glint.
        if i % 12 == 0 && sx >= 1 && sx + 1 < width && sy >= 1 && sy + 1 < max_rows {
            let halo = argb(bright / 3, 220, 244, 255);
            for (ox, oy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
                let nx = (sx as isize + ox) as usize;
                let ny = (sy as isize + oy) as usize;
                let nidx = ny * width + nx;
                if nidx < buf.len() {
                    buf[nidx] = blend_argb(buf[nidx], halo, 255);
                }
            }
        }
    }
}

/// Convenience helper that renders the procedural Aurora wallpaper directly onto a [`Canvas`].
pub fn render_aurora_wallpaper_to_canvas(canvas: &mut Canvas<'_>, theme: AeroThemeColor) {
    let w = canvas.width();
    let h = canvas.height();
    let stride = canvas.stride();
    if w == 0 || h == 0 {
        return;
    }
    if stride == w as usize {
        render_aurora_wallpaper(canvas.pixels_mut(), w, h, theme);
    } else {
        let mut tmp = vec![0u32; (w as usize) * (h as usize)];
        render_aurora_wallpaper(&mut tmp, w, h, theme);
        canvas.blit_opaque_subrect(canvas.bounds(), &tmp, w as usize);
    }
}
