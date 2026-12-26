//! Windows Vista / Windows 7 Aero Glass palette, fast O(1)-per-pixel 2-pass separable
//! frosted glass box blur (`blur_rect_box2`), diagonal glossy reflections, and layered glass panels.

use alloc::vec;
use astralis_abi::AeroThemeColor;
use astralis_font::{blend_argb, div255_round};

use crate::canvas::{
    alpha_of, argb, darken, lighten, rounded_rect_coverage_corners, scale_alpha, with_alpha,
    Canvas, Rect,
};

// ============================================================================
// Aero Theme Palette
// ============================================================================

/// Complete Windows Vista / Windows 7 Aero Glass color palette derived from [`AeroThemeColor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AeroPalette {
    pub theme: AeroThemeColor,
    /// Primary translucent Aero glass tint (`0xAARRGGBB`) for focused glass chrome.
    pub glass_tint: u32,
    /// Lighter, desaturated translucent glass tint for unfocused windows.
    pub glass_tint_inactive: u32,
    /// Subtle bright glass top-edge highlight gradient color.
    pub glass_top_highlight: u32,
    /// Subtle deeper glass bottom shade gradient color.
    pub glass_bottom_shade: u32,
    /// Iconic diagonal glossy Aero glass reflection streak color.
    pub reflection_sheen: u32,
    /// Crisp 1px bright translucent inner highlight border.
    pub inner_border: u32,
    /// Crisp 1px dark outer rim for focused windows.
    pub outer_border: u32,
    /// Softer outer rim for unfocused windows.
    pub outer_border_inactive: u32,
    /// Solid accent color (`0xFFRRGGBB`) for selections, links, and active indicators.
    pub accent: u32,
    /// Brighter accent tint for glossy button tops and hover auras.
    pub accent_light: u32,
    /// Deeper accent shade for glossy button bottoms and active borders.
    pub accent_dark: u32,
    /// Active titlebar caption text color (dark charcoal for crisp readability over white glow).
    pub caption_text: u32,
    /// Inactive titlebar caption text color.
    pub caption_text_inactive: u32,
    /// Active titlebar radiant Aero glow halo (`0xAARRGGBB`, authentic Vista/7 white glow).
    pub caption_glow: u32,
    /// Rich translucent dark glass tint for the Aero Taskbar & Start Menu outer frame.
    pub taskbar_tint: u32,
    /// Aero Snap translucent preview interior fill.
    pub snap_fill: u32,
    /// Aero Snap crisp luminous preview outline.
    pub snap_border: u32,
    /// Default crisp light client area background.
    pub surface_bg: u32,
    /// Subtle panel card background.
    pub card_bg: u32,
    /// Primary dark UI text color on light surfaces.
    pub text_primary: u32,
    /// Secondary muted UI text color on light surfaces.
    pub text_secondary: u32,
}

impl AeroPalette {
    /// Builds an authentic Windows Vista / Windows 7 Aero Glass palette for `theme`.
    pub const fn from_theme(theme: AeroThemeColor) -> Self {
        let base_tint = theme.tint_argb();
        let accent = 0xFF00_0000 | (theme.accent_rgb() & 0x00FF_FFFF);
        let accent_light = lighten(accent, 92);
        let accent_dark = darken(accent, 64);

        let (glass_tint, glass_tint_inactive, taskbar_tint, outer_border, reflection_sheen) =
            match theme {
                AeroThemeColor::Sky => (
                    base_tint,          // 0x884594D6
                    0x58B4_D2EC,        // soft pale sky when unfocused
                    0xB814_2C46,        // rich deep Vista/7 midnight-blue taskbar glass
                    0xDC1B_3854,        // deep steel-blue outer rim
                    0x34E8_F6FF,        // crisp ice-white diagonal sheen
                ),
                AeroThemeColor::Frost => (
                    base_tint,          // 0x78C8DEEE
                    0x50D8_E6F2,
                    0xA824_384C,
                    0xD046_607A,
                    0x40FF_FFFF,
                ),
                AeroThemeColor::Aurora => (
                    base_tint,          // 0x882EA8B8
                    0x56A0_D4DC,
                    0xB80E_2E38,
                    0xDC13_4650,
                    0x38D8_FFF8,
                ),
                AeroThemeColor::Graphite => (
                    base_tint,          // 0x9838424E
                    0x608E_98A6,
                    0xC414_1922,
                    0xE418_1E26,
                    0x30E4_EEFA,
                ),
                AeroThemeColor::Emerald => (
                    base_tint,          // 0x88249B6E
                    0x569C_D4BE,
                    0xB80F_3226,
                    0xDC14_4834,
                    0x36DC_FFF0,
                ),
                AeroThemeColor::Ruby => (
                    base_tint,          // 0x88B83646
                    0x58D8_A2AA,
                    0xB838_141E,
                    0xDC54_1822,
                    0x34FF_E8EE,
                ),
            };

        Self {
            theme,
            glass_tint,
            glass_tint_inactive,
            glass_top_highlight: 0x4EFF_FFFF,
            glass_bottom_shade: 0x2608_121E,
            reflection_sheen,
            inner_border: 0xAAFF_FFFF,
            outer_border,
            outer_border_inactive: 0x9838_4A5E,
            accent,
            accent_light,
            accent_dark,
            caption_text: 0xFF0A_121C,
            caption_text_inactive: 0xD828_3444,
            caption_glow: 0xF0FF_FFFF,
            taskbar_tint,
            snap_fill: with_alpha(accent_light, 0x48),
            snap_border: with_alpha(lighten(accent, 140), 0xE8),
            surface_bg: 0xFFF4_F7FB,
            card_bg: 0xFFFC_FDFF,
            text_primary: 0xFF14_1C28,
            text_secondary: 0xFF52_6276,
        }
    }
}

// ============================================================================
// Fast Real-Time O(1)-Per-Pixel 2-Pass Separable Frosted Glass Box Blur
// ============================================================================

/// Runs one separable horizontal + vertical sliding-window box blur pass (`O(1)` per pixel)
/// in integer RGB channels on a tightly-packed `w * h` pixel buffer.
fn box_blur_pass_rgb(src_dst: &mut [u32], tmp: &mut [u32], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let d = 2 * radius + 1;
    let inv = ((1u64 << 20) + (d as u64 / 2)) / (d as u64);

    // Pass A: Horizontal sliding window (src_dst -> tmp)
    for y in 0..h {
        let row = y * w;
        let first = src_dst[row];
        let mut sr = ((first >> 16) & 0xFF) * (radius as u32 + 1);
        let mut sg = ((first >> 8) & 0xFF) * (radius as u32 + 1);
        let mut sb = (first & 0xFF) * (radius as u32 + 1);

        for k in 1..=radius {
            let p = src_dst[row + k.min(w - 1)];
            sr += (p >> 16) & 0xFF;
            sg += (p >> 8) & 0xFF;
            sb += p & 0xFF;
        }

        for x in 0..w {
            let r = ((sr as u64 * inv + (1 << 19)) >> 20).min(255) as u32;
            let g = ((sg as u64 * inv + (1 << 19)) >> 20).min(255) as u32;
            let b = ((sb as u64 * inv + (1 << 19)) >> 20).min(255) as u32;
            tmp[row + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;

            if x + 1 < w {
                let out_px = src_dst[row + x.saturating_sub(radius)];
                let in_px = src_dst[row + (x + radius + 1).min(w - 1)];
                sr = sr + ((in_px >> 16) & 0xFF) - ((out_px >> 16) & 0xFF);
                sg = sg + ((in_px >> 8) & 0xFF) - ((out_px >> 8) & 0xFF);
                sb = sb + (in_px & 0xFF) - (out_px & 0xFF);
            }
        }
    }

    // Pass B: Row-major cache-friendly vertical sliding window (tmp -> src_dst)
    let mut acc_r = vec![0u32; w];
    let mut acc_g = vec![0u32; w];
    let mut acc_b = vec![0u32; w];

    let init_mult = radius as u32 + 1;
    for x in 0..w {
        let p = tmp[x];
        acc_r[x] = ((p >> 16) & 0xFF) * init_mult;
        acc_g[x] = ((p >> 8) & 0xFF) * init_mult;
        acc_b[x] = (p & 0xFF) * init_mult;
    }
    for k in 1..=radius {
        let r_off = k.min(h - 1) * w;
        for x in 0..w {
            let p = tmp[r_off + x];
            acc_r[x] += (p >> 16) & 0xFF;
            acc_g[x] += (p >> 8) & 0xFF;
            acc_b[x] += p & 0xFF;
        }
    }

    for y in 0..h {
        let dst_row = y * w;
        for x in 0..w {
            let r = ((acc_r[x] as u64 * inv + (1 << 19)) >> 20).min(255) as u32;
            let g = ((acc_g[x] as u64 * inv + (1 << 19)) >> 20).min(255) as u32;
            let b = ((acc_b[x] as u64 * inv + (1 << 19)) >> 20).min(255) as u32;
            src_dst[dst_row + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }

        if y + 1 < h {
            let out_row = y.saturating_sub(radius) * w;
            let in_row = (y + radius + 1).min(h - 1) * w;
            if out_row != in_row {
                for x in 0..w {
                    let out_px = tmp[out_row + x];
                    let in_px = tmp[in_row + x];
                    acc_r[x] = acc_r[x] + ((in_px >> 16) & 0xFF) - ((out_px >> 16) & 0xFF);
                    acc_g[x] = acc_g[x] + ((in_px >> 8) & 0xFF) - ((out_px >> 8) & 0xFF);
                    acc_b[x] = acc_b[x] + (in_px & 0xFF) - (out_px & 0xFF);
                }
            }
        }
    }
}

/// Performs a 2-pass separable box blur on a tightly-packed `w * h` ARGB buffer in place.
/// Two cascaded box passes produce a smooth triangular/quasi-Gaussian frosted glass blur in `O(1)` per pixel.
pub fn blur_buffer_box2(buf: &mut [u32], w: usize, h: usize, radius: u32) {
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let count = match w.checked_mul(h) {
        Some(n) if n <= buf.len() => n,
        _ => return,
    };
    let r = (radius as usize).min(48);
    let mut tmp = vec![0u32; count];
    // Split the radius cleanly across 2 cascaded passes for extra smooth falloff.
    let r1 = r;
    let r2 = (r * 3 / 4).max(1);
    box_blur_pass_rgb(&mut buf[..count], &mut tmp, w, h, r1);
    box_blur_pass_rgb(&mut buf[..count], &mut tmp, w, h, r2);
}

/// Applies real-time 2-pass separable horizontal + vertical sliding-window frosted glass blur
/// directly to `rect` on `canvas` (clipped safely to canvas bounds and active clip).
pub fn blur_rect_box2(canvas: &mut Canvas<'_>, rect: Rect, radius: u32) {
    if radius == 0 || rect.is_empty() {
        return;
    }
    let vis = rect.intersect(canvas.effective_clip());
    if vis.is_empty() {
        return;
    }

    let r = radius.min(48);
    // Include up to `r` pixels of real canvas context outside `vis` when available so blur edges are seamless.
    let pad = r as i32;
    let sample = vis.outset(pad, pad).intersect(canvas.bounds());
    if sample.is_empty() {
        return;
    }

    let sw = sample.w as usize;
    let sh = sample.h as usize;
    let mut patch = vec![0u32; sw * sh];
    let stride = canvas.stride();
    {
        let fb = canvas.pixels();
        let sx0 = sample.x as usize;
        for row in 0..sh {
            let src_start = (sample.y as usize + row) * stride + sx0;
            let dst_start = row * sw;
            if src_start + sw <= fb.len() {
                patch[dst_start..dst_start + sw].copy_from_slice(&fb[src_start..src_start + sw]);
            }
        }
    }

    blur_buffer_box2(&mut patch, sw, sh, r);

    // Write back only the clipped `vis` rectangle.
    let ox = (vis.x - sample.x) as usize;
    let oy = (vis.y - sample.y) as usize;
    let vw = vis.w as usize;
    let vh = vis.h as usize;
    let vx0 = vis.x as usize;
    let fb = canvas.pixels_mut();
    for row in 0..vh {
        let src_start = (oy + row) * sw + ox;
        let dst_start = (vis.y as usize + row) * stride + vx0;
        if dst_start + vw <= fb.len() && src_start + vw <= patch.len() {
            fb[dst_start..dst_start + vw].copy_from_slice(&patch[src_start..src_start + vw]);
        }
    }
}

// ============================================================================
// Diagonal Glossy Aero Glass Reflections & Multi-Layer Drop Shadow
// ============================================================================

/// Computes the iconic Windows Vista / Windows 7 screen-space diagonal Aero glass sheen
/// intensity (`0..=255`) at screen pixel `(px, py)`.
#[inline]
fn aero_diagonal_reflection_weight(px: i32, py: i32) -> u8 {
    // Classic slanted reflection bands gliding smoothly in screen space as windows move.
    let diag = (px + (py * 3) / 4).rem_euclid(340);

    // Band 1: Wide soft translucent glass reflection (diag in 24..108)
    let b1 = if (24..108).contains(&diag) {
        let center = 66;
        let dist = (diag - center).abs();
        let w = (42 - dist).max(0) as u32;
        ((w * 150) / 42) as u8
    } else {
        0
    };

    // Band 2: Crisp narrow glossy catch-light streak (diag in 118..146)
    let b2 = if (118..146).contains(&diag) {
        let center = 132;
        let dist = (diag - center).abs();
        let w = (14 - dist).max(0) as u32;
        ((w * 230) / 14) as u8
    } else {
        0
    };

    // Band 3: Subtle secondary wide sheen (diag in 210..274)
    let b3 = if (210..274).contains(&diag) {
        let center = 242;
        let dist = (diag - center).abs();
        let w = (32 - dist).max(0) as u32;
        ((w * 105) / 32) as u8
    } else {
        0
    };

    b1.max(b2).max(b3)
}

/// Draws a soft multi-layer Vista/7 drop shadow around `rect` (expanding outward with subtle downward offset).
pub fn draw_aero_drop_shadow(canvas: &mut Canvas<'_>, rect: Rect, radius: u32, focused: bool) {
    if rect.is_empty() {
        return;
    }
    let layers: &[(i32, i32, u8)] = if focused {
        // (outset_px, y_offset_px, alpha)
        &[(7, 3, 10), (5, 2, 18), (3, 2, 28), (1, 1, 44)]
    } else {
        &[(4, 2, 10), (2, 1, 20), (1, 1, 30)]
    };

    for &(outset, dy, alpha) in layers {
        let shadow_rect = rect.outset(outset, outset).translate(0, dy);
        let r = if radius > 0 {
            radius.saturating_add(outset as u32)
        } else {
            outset as u32
        };
        canvas.fill_rounded_rect(shadow_rect, r, argb(alpha, 0, 6, 16));
    }
}

/// Fine-grained configuration for [`draw_aero_glass_panel_ex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AeroGlassOptions {
    pub theme: AeroThemeColor,
    pub blur_radius: u32,
    pub opacity: u8,
    pub r_tl: u32,
    pub r_tr: u32,
    pub r_br: u32,
    pub r_bl: u32,
    pub focused: bool,
    pub draw_shadow: bool,
    pub draw_reflections: bool,
    pub draw_borders: bool,
    /// Optional explicit tint override (e.g., rich dark taskbar tint).
    pub custom_tint: Option<u32>,
}

impl AeroGlassOptions {
    /// Standard focused Vista/7 Aero glass panel configuration.
    pub const fn standard(theme: AeroThemeColor, radius: u32, blur_radius: u32, opacity: u8) -> Self {
        Self {
            theme,
            blur_radius,
            opacity,
            r_tl: radius,
            r_tr: radius,
            r_br: radius,
            r_bl: radius,
            focused: true,
            draw_shadow: true,
            draw_reflections: true,
            draw_borders: true,
            custom_tint: None,
        }
    }
}

/// Renders an authentic Windows Vista / Windows 7 Aero Glass panel onto `canvas`:
/// 1. Captures and runs real 2-pass separable frosted-glass blur on the pixels underneath `rect`.
/// 2. Draws a soft multi-layer outer drop shadow around `rect`.
/// 3. Composites the frosted blurred glass cleanly inside anti-aliased rounded corners.
/// 4. Applies the translucent Aero theme tint + subtle vertical glass depth gradient.
/// 5. Overlays the iconic Windows Vista/7 diagonal glossy reflection bands.
/// 6. Draws a crisp 1px luminous translucent white inner border + 1px dark outer rim.
pub fn draw_aero_glass_panel(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    radius: u32,
    theme: AeroThemeColor,
    blur_radius: u32,
    opacity: u8,
) {
    let opts = AeroGlassOptions::standard(theme, radius, blur_radius, opacity);
    draw_aero_glass_panel_ex(canvas, rect, opts);
}

/// Extended Aero Glass panel renderer supporting unfocused states, taskbar flat glass,
/// custom corner radii, and optional drop shadows.
pub fn draw_aero_glass_panel_ex(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    opts: AeroGlassOptions,
) {
    if rect.is_empty() {
        return;
    }
    let vis = rect.intersect(canvas.effective_clip());
    if vis.is_empty() {
        return;
    }

    let palette = AeroPalette::from_theme(opts.theme);
    let max_r = (rect.w / 2).min(rect.h / 2);
    let tl = opts.r_tl.min(max_r);
    let tr = opts.r_tr.min(max_r);
    let br = opts.r_br.min(max_r);
    let bl = opts.r_bl.min(max_r);

    // Step 1: Capture true underlying pixels before drop shadow and run real frosted blur.
    let blur_r = opts.blur_radius.min(48);
    let pad = blur_r as i32;
    let sample = vis.outset(pad, pad).intersect(canvas.bounds());
    let sw = sample.w as usize;
    let sh = sample.h as usize;
    let mut blurred_patch = vec![0u32; sw * sh];
    if sw > 0 && sh > 0 {
        let stride = canvas.stride();
        let fb = canvas.pixels();
        let sx0 = sample.x as usize;
        for row in 0..sh {
            let src_start = (sample.y as usize + row) * stride + sx0;
            let dst_start = row * sw;
            if src_start + sw <= fb.len() {
                blurred_patch[dst_start..dst_start + sw]
                    .copy_from_slice(&fb[src_start..src_start + sw]);
            }
        }
        if blur_r > 0 {
            blur_buffer_box2(&mut blurred_patch, sw, sh, blur_r);
        }
    }

    // Step 2: Soft multi-layer outer drop shadow underneath the glass panel.
    if opts.draw_shadow {
        draw_aero_drop_shadow(canvas, rect, tl.max(tr), opts.focused);
    }

    // Step 3: Composite blurred backdrop + translucent Aero tint + vertical glass sheen + diagonal reflections
    // in a single tight clipped pass respecting AA rounded corner coverage!
    let base_tint = opts.custom_tint.unwrap_or(if opts.focused {
        palette.glass_tint
    } else {
        palette.glass_tint_inactive
    });
    // Modulate base tint alpha by requested opacity (255 = full palette tint, 0 = crystal clear glass).
    let eff_tint = scale_alpha(base_tint, opts.opacity);
    let top_glow = if opts.focused {
        palette.glass_top_highlight
    } else {
        scale_alpha(palette.glass_top_highlight, 180)
    };
    let bot_shade = if opts.focused {
        palette.glass_bottom_shade
    } else {
        scale_alpha(palette.glass_bottom_shade, 140)
    };
    let sheen_color = if opts.focused {
        palette.reflection_sheen
    } else {
        scale_alpha(palette.reflection_sheen, 150)
    };

    let ox = (vis.x - sample.x) as usize;
    let oy = (vis.y - sample.y) as usize;
    let stride = canvas.stride();
    let fb = canvas.pixels_mut();

    for y in vis.y..vis.bottom() {
        let ly = (y - rect.y) as u32;
        // Vertical glass luminance profile: bright top sheen in upper 38%, gentle depth shade near bottom.
        let top_band = ((rect.h as u64 * 38) / 100) as u32;
        let top_spec_a = if ly == 1 {
            0x70u8
        } else if ly < top_band {
            let span = top_band.max(1);
            let frac = span.saturating_sub(ly);
            div255_round((alpha_of(top_glow) as u32) * frac * 255 / span).min(255) as u8
        } else {
            0
        };
        let bot_shade_a = if ly > rect.h / 2 {
            let span = (rect.h - rect.h / 2).max(1);
            let frac = ly - rect.h / 2;
            div255_round((alpha_of(bot_shade) as u32) * frac * 255 / span).min(255) as u8
        } else {
            0
        };
        let v_top_c = with_alpha(top_glow, top_spec_a);
        let v_bot_c = with_alpha(bot_shade, bot_shade_a);

        let patch_row = (oy + (y - vis.y) as usize) * sw;
        let fb_row = (y as usize) * stride;

        for x in vis.x..vis.right() {
            let cov = rounded_rect_coverage_corners(rect, x, y, tl, tr, br, bl);
            if cov == 0 {
                continue;
            }
            let fb_idx = fb_row + (x as usize);
            if fb_idx >= fb.len() {
                continue;
            }
            let p_idx = patch_row + ox + (x - vis.x) as usize;
            let mut glass_px = if p_idx < blurred_patch.len() {
                blurred_patch[p_idx]
            } else {
                fb[fb_idx]
            };

            // Layer 3a: Translucent Aero tint overlay
            if alpha_of(eff_tint) > 0 {
                glass_px = blend_argb(glass_px, eff_tint, 255);
            }
            // Layer 3b: Vertical subtle glass highlight / bottom depth shade
            if top_spec_a > 0 {
                glass_px = blend_argb(glass_px, v_top_c, 255);
            } else if bot_shade_a > 0 {
                glass_px = blend_argb(glass_px, v_bot_c, 255);
            }
            // Layer 3c: Iconic Vista/7 diagonal glossy reflection bands
            if opts.draw_reflections {
                let refl_w = aero_diagonal_reflection_weight(x, y);
                if refl_w > 0 {
                    glass_px = blend_argb(glass_px, sheen_color, refl_w);
                }
            }

            if cov == 255 {
                fb[fb_idx] = 0xFF00_0000 | (glass_px & 0x00FF_FFFF);
            } else {
                fb[fb_idx] = blend_argb(fb[fb_idx], 0xFF00_0000 | (glass_px & 0x00FF_FFFF), cov);
            }
        }
    }

    // Step 4: Crisp 1px bright translucent white inner highlight border + 1px dark outer rim.
    if opts.draw_borders {
        let inner = rect.inset(1, 1);
        if !inner.is_empty() {
            let inner_col = if opts.focused {
                palette.inner_border
            } else {
                scale_alpha(palette.inner_border, 170)
            };
            canvas.stroke_rounded_rect_corners(
                inner,
                tl.saturating_sub(1),
                tr.saturating_sub(1),
                br.saturating_sub(1),
                bl.saturating_sub(1),
                inner_col,
            );
        }
        let outer_col = if opts.focused {
            palette.outer_border
        } else {
            palette.outer_border_inactive
        };
        canvas.stroke_rounded_rect_corners(rect, tl, tr, br, bl, outer_col);
    }
}
