//! Windows Vista / Windows 7 Aero Glass UI widget toolkit:
//! glass windows with glowing caption buttons, two-tone glossy Aero buttons,
//! emerald specular progress bars, IME-aware text inputs, tabs, sliders, cards,
//! Start Orb, and the classic white Windows Aero cursor.

use astralis_abi::AeroThemeColor;
use astralis_font::FontRenderer;

use crate::canvas::{argb, darken, lighten, scale_alpha, with_alpha, Canvas, Rect};
use crate::glass::{draw_aero_glass_panel_ex, AeroGlassOptions, AeroPalette};

// ============================================================================
// Window Chrome Geometry & Caption Buttons
// ============================================================================

/// Standard height of an Aero Glass window titlebar in pixels.
pub const AERO_TITLEBAR_HEIGHT: u32 = 30;
/// Standard glass frame border thickness (left, right, bottom) for normal windows.
pub const AERO_BORDER_WIDTH: u32 = 6;
/// Standard outer corner radius for normal Aero windows.
pub const AERO_CORNER_RADIUS: u32 = 7;
/// Height of the Windows 7 caption button cluster (flush with top edge).
pub const CAPTION_BTN_HEIGHT: u32 = 20;
/// Width of Minimize and Maximize/Restore caption buttons.
pub const CAPTION_MINMAX_WIDTH: u32 = 28;
/// Width of the iconic wide Windows 7 ruby-red Close caption button.
pub const CAPTION_CLOSE_WIDTH: u32 = 44;

/// Interactive window caption button identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionButton {
    #[default]
    None,
    Minimize,
    Maximize,
    Close,
}

/// Bounding rectangles for the three Aero caption buttons on a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptionButtonRects {
    pub minimize: Rect,
    pub maximize: Rect,
    pub close: Rect,
}

impl CaptionButtonRects {
    /// Returns the union rectangle enclosing the entire caption button cluster.
    pub const fn cluster(self) -> Rect {
        self.minimize.union(self.maximize).union(self.close)
    }

    /// Hit-tests point `(x, y)` against the three caption buttons.
    pub const fn hit_test(self, x: i32, y: i32) -> CaptionButton {
        if self.close.contains(x, y) {
            CaptionButton::Close
        } else if self.maximize.contains(x, y) {
            CaptionButton::Maximize
        } else if self.minimize.contains(x, y) {
            CaptionButton::Minimize
        } else {
            CaptionButton::None
        }
    }
}

/// Computes the client inner content [`Rect`] of an Aero window.
pub const fn window_client_rect(rect: Rect, maximized: bool) -> Rect {
    let border = if maximized { 0 } else { AERO_BORDER_WIDTH };
    let top = AERO_TITLEBAR_HEIGHT;
    let inner_w = rect.w.saturating_sub(border * 2);
    let inner_h = rect.h.saturating_sub(top + border);
    if inner_w == 0 || inner_h == 0 {
        return Rect::EMPTY;
    }
    Rect::new(
        rect.x.saturating_add(border as i32),
        rect.y.saturating_add(top as i32),
        inner_w,
        inner_h,
    )
}

/// Computes the draggable titlebar [`Rect`] of an Aero window.
pub const fn window_titlebar_rect(rect: Rect, _maximized: bool) -> Rect {
    let h = if rect.h < AERO_TITLEBAR_HEIGHT {
        rect.h
    } else {
        AERO_TITLEBAR_HEIGHT
    };
    Rect::new(rect.x, rect.y, rect.w, h)
}

/// Computes the top-right Windows 7 caption button rectangles for `rect`.
pub const fn window_caption_rects(rect: Rect, maximized: bool) -> CaptionButtonRects {
    let right_margin = if maximized { 4 } else { 7 };
    let total_w = CAPTION_MINMAX_WIDTH * 2 + CAPTION_CLOSE_WIDTH;
    if rect.w < total_w + right_margin + 8 || rect.h < CAPTION_BTN_HEIGHT + 2 {
        return CaptionButtonRects {
            minimize: Rect::EMPTY,
            maximize: Rect::EMPTY,
            close: Rect::EMPTY,
        };
    }
    let y = rect.y.saturating_add(1);
    let close_x = rect.right().saturating_sub((right_margin + CAPTION_CLOSE_WIDTH) as i32);
    let max_x = close_x.saturating_sub(CAPTION_MINMAX_WIDTH as i32);
    let min_x = max_x.saturating_sub(CAPTION_MINMAX_WIDTH as i32);

    CaptionButtonRects {
        minimize: Rect::new(min_x, y, CAPTION_MINMAX_WIDTH, CAPTION_BTN_HEIGHT),
        maximize: Rect::new(max_x, y, CAPTION_MINMAX_WIDTH, CAPTION_BTN_HEIGHT),
        close: Rect::new(close_x, y, CAPTION_CLOSE_WIDTH, CAPTION_BTN_HEIGHT),
    }
}

// ============================================================================
// Aero Glass Window Frame
// ============================================================================

/// Renders an authentic Windows Vista / Windows 7 Aero Glass window chrome with:
/// - Real frosted-glass blurred borders & titlebar with diagonal reflections
/// - Rounded outer corners (square when `maximized`)
/// - Radiant white-halo glowing Aero titlebar text
/// - Glossy metallic Minimize (`_`), Maximize/Restore (`□`), and signature glowing ruby-red Close (`✕`) buttons
/// - Recessed inner client frame filled with clean Vista/7 surface background
///
/// Returns the client inner [`Rect`] where the application should render its contents.
#[allow(clippy::too_many_arguments)]
pub fn draw_aero_window(
    canvas: &mut Canvas<'_>,
    title: &str,
    rect: Rect,
    focused: bool,
    maximized: bool,
    hover_btn: CaptionButton,
    theme: AeroThemeColor,
    blur_radius: u32,
    opacity: u8,
    font: &FontRenderer<'_>,
) -> Rect {
    if rect.is_empty() {
        return Rect::EMPTY;
    }

    let palette = AeroPalette::from_theme(theme);
    let radius = if maximized { 0 } else { AERO_CORNER_RADIUS };

    // 1. Real frosted-glass outer frame & drop shadow.
    let glass_opts = AeroGlassOptions {
        theme,
        blur_radius,
        opacity,
        r_tl: radius,
        r_tr: radius,
        r_br: if maximized { 0 } else { radius.min(5) },
        r_bl: if maximized { 0 } else { radius.min(5) },
        focused,
        draw_shadow: !maximized,
        draw_reflections: true,
        draw_borders: true,
        custom_tint: None,
    };
    draw_aero_glass_panel_ex(canvas, rect, glass_opts);

    // 2. Caption buttons cluster (Minimize, Maximize/Restore, glowing Ruby-Red Close).
    let btns = window_caption_rects(rect, maximized);
    draw_caption_cluster(canvas, btns, focused, maximized, hover_btn);

    // 3. Glowing Aero titlebar text (clipped so it never collides with caption buttons).
    let title_x = rect.x + 12;
    let title_right = if !btns.minimize.is_empty() {
        btns.minimize.x - 8
    } else {
        rect.right() - 10
    };
    if title_right > title_x && !title.is_empty() {
        let size_px = 14u16;
        let (_, th) = font.measure_str(size_px, title);
        let title_y = rect.y + ((AERO_TITLEBAR_HEIGHT.saturating_sub(th)) / 2) as i32;
        let title_clip = Rect::from_ltrb(
            title_x.saturating_sub(4),
            rect.y + 1,
            title_right,
            rect.y + AERO_TITLEBAR_HEIGHT as i32,
        );
        let fg = if focused {
            palette.caption_text
        } else {
            palette.caption_text_inactive
        };
        let glow = if focused {
            palette.caption_glow
        } else {
            scale_alpha(palette.caption_glow, 175)
        };
        canvas.with_clip(title_clip, |c| {
            c.draw_text_glow(font, size_px, title_x, title_y, title, fg, glow);
        });
    }

    // 4. Crisp recessed inner client frame.
    let client = window_client_rect(rect, maximized);
    if !client.is_empty() {
        // Outer luminous glass bevel around client area + crisp 1px dark separator rim.
        let rim = client.outset(1, 1);
        let outer_bevel = client.outset(2, 2);
        canvas.stroke_rect(outer_bevel, 0x64FF_FFFF);
        canvas.stroke_rect(rim, if focused { 0xB820_3448 } else { 0x8046_586C });
        canvas.fill_rect(client, palette.surface_bg);
    }

    client
}

/// Draws the iconic Windows 7 recessed glassy caption button cluster (`_`, `□`, ruby-red `✕`).
fn draw_caption_cluster(
    canvas: &mut Canvas<'_>,
    btns: CaptionButtonRects,
    focused: bool,
    maximized: bool,
    hover_btn: CaptionButton,
) {
    let cluster = btns.cluster();
    if cluster.is_empty() {
        return;
    }

    // Soft bright outer halo around the hovered caption button (authentic Windows 7 glow!).
    match hover_btn {
        CaptionButton::Close => {
            canvas.fill_rounded_rect(btns.close.outset(2, 2), 5, 0x58FF_3828);
        }
        CaptionButton::Maximize => {
            canvas.fill_rounded_rect(btns.maximize.outset(2, 2), 4, 0x5040_C8FF);
        }
        CaptionButton::Minimize => {
            canvas.fill_rounded_rect(btns.minimize.outset(2, 2), 4, 0x5040_C8FF);
        }
        CaptionButton::None => {}
    }

    // Subtle glass rim framing the whole 3-button capsule.
    canvas.stroke_rounded_rect_corners(cluster.outset(1, 0), 0, 0, 4, 4, 0x70FF_FFFF);

    // --- Minimize button ---
    draw_single_caption_bg(
        canvas,
        btns.minimize,
        false,
        focused,
        hover_btn == CaptionButton::Minimize,
        0,
        0,
        0,
        3,
    );
    // Minimize glyph: crisp horizontal bar with subtle shadow.
    let mx = btns.minimize.x + (btns.minimize.w as i32 - 9) / 2;
    let my = btns.minimize.y + btns.minimize.h as i32 - 6;
    canvas.fill_rect(Rect::new(mx, my + 1, 9, 2), 0x8808_121E);
    canvas.fill_rect(Rect::new(mx, my, 9, 2), 0xF8FF_FFFF);

    // --- Maximize / Restore button ---
    draw_single_caption_bg(
        canvas,
        btns.maximize,
        false,
        focused,
        hover_btn == CaptionButton::Maximize,
        0,
        0,
        0,
        0,
    );
    let qx = btns.maximize.x + (btns.maximize.w as i32 - 9) / 2;
    let qy = btns.maximize.y + (btns.maximize.h as i32 - 8) / 2;
    if maximized {
        // Double overlapping restore squares
        let back = Rect::new(qx + 2, qy, 7, 6);
        let front = Rect::new(qx, qy + 2, 7, 6);
        canvas.stroke_rect(back.translate(0, 1), 0x8008_121E);
        canvas.stroke_rect(back, 0xF4FF_FFFF);
        canvas.fill_rect(Rect::new(back.x, back.y + 1, back.w, 1), 0xF4FF_FFFF);
        canvas.stroke_rect(front.translate(0, 1), 0x8008_121E);
        canvas.stroke_rect(front, 0xFCFF_FFFF);
        canvas.fill_rect(Rect::new(front.x, front.y + 1, front.w, 1), 0xFCFF_FFFF);
    } else {
        // Classic Windows 7 single maximize square with thicker top titlebar stroke
        let sq = Rect::new(qx, qy, 9, 8);
        canvas.stroke_rect(sq.translate(0, 1), 0x8808_121E);
        canvas.stroke_rect(sq, 0xFCFF_FFFF);
        canvas.fill_rect(Rect::new(sq.x, sq.y + 1, sq.w, 1), 0xFCFF_FFFF);
    }

    // --- Signature Glowing Ruby-Red Close button ---
    draw_single_caption_bg(
        canvas,
        btns.close,
        true,
        focused,
        hover_btn == CaptionButton::Close,
        0,
        0,
        3,
        0,
    );
    let cx = btns.close.x + btns.close.w as i32 / 2;
    let cy = btns.close.y + btns.close.h as i32 / 2;
    // Soft dark drop shadow beneath X
    canvas.draw_line(cx - 4, cy - 3, cx + 4, cy + 5, 0x9020_0404);
    canvas.draw_line(cx + 4, cy - 3, cx - 4, cy + 5, 0x9020_0404);
    // Crisp 2px pure-white X glyph
    canvas.draw_line(cx - 4, cy - 4, cx + 4, cy + 4, 0xFFFF_FFFF);
    canvas.draw_line(cx - 3, cy - 4, cx + 5, cy + 4, 0xD8FF_FFFF);
    canvas.draw_line(cx + 4, cy - 4, cx - 4, cy + 4, 0xFFFF_FFFF);
    canvas.draw_line(cx + 5, cy - 4, cx - 3, cy + 4, 0xD8FF_FFFF);

    // Subtle 1px dividers between the three buttons + dark outer capsule border.
    canvas.fill_rect(
        Rect::new(btns.maximize.x, cluster.y, 1, cluster.h),
        0x8814_202E,
    );
    canvas.fill_rect(
        Rect::new(btns.close.x, cluster.y, 1, cluster.h),
        0x8814_202E,
    );
    canvas.stroke_rounded_rect_corners(cluster, 0, 0, 3, 3, 0xB818_2638);
}

#[allow(clippy::too_many_arguments)]
fn draw_single_caption_bg(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    is_close: bool,
    focused: bool,
    hovered: bool,
    r_tl: u32,
    r_tr: u32,
    r_br: u32,
    r_bl: u32,
) {
    if rect.is_empty() {
        return;
    }
    let half_h = rect.h / 2;
    let top_rect = Rect::new(rect.x, rect.y, rect.w, half_h);
    let bot_rect = Rect::new(rect.x, rect.y + half_h as i32, rect.w, rect.h - half_h);

    let (t0, t1, b0, b1) = if is_close {
        if hovered {
            // Luminous fiery ruby-red hover glow!
            (0xF4FF_9A8E, 0xF4EE_4A3A, 0xF8D8_1E14, 0xF8EE_5434)
        } else if focused {
            // Classic Windows 7 glossy ruby-red Close button
            (0xE0EC_948C, 0xE0CE_4D44, 0xE8AD_2820, 0xE8C8_4E40)
        } else {
            // Unfocused translucent glass (soft muted blush)
            (0x74F4_D4D4, 0x64C8_9A9A, 0x6890_6868, 0x68B4_8C8C)
        }
    } else if hovered {
        // Icy luminous Aero blue hover glow!
        (0xE8B4_EAFF, 0xE858_B8F2, 0xEC18_7EC8, 0xEC5A_C6F8)
    } else if focused {
        // Glossy metallic translucent Vista/7 glass button
        (0x88EA_F4FC, 0x7098_B4CC, 0x7856_748E, 0x7882_A6C4)
    } else {
        (0x64EA_F2F8, 0x50A0_B4C4, 0x546E_8294, 0x5494_AAC0)
    };

    canvas.fill_rounded_gradient_v_corners(top_rect, r_tl, r_tr, 0, 0, t0, t1);
    canvas.fill_rounded_gradient_v_corners(bot_rect, 0, 0, r_br, r_bl, b0, b1);

    // Inner bright specular highlight along top/sides
    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.fill_rect(Rect::new(inner.x, inner.y, inner.w, 1), 0x66FF_FFFF);
    }
}

// ============================================================================
// Glossy Aero Button
// ============================================================================

/// Draws a classic Windows Vista / Windows 7 glossy two-tone split Aero button
/// with luminous sky-blue hover/primary focus aura.
#[allow(clippy::too_many_arguments)]
pub fn draw_aero_button(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    label: &str,
    primary: bool,
    hovered: bool,
    pressed: bool,
    disabled: bool,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }

    let radius = 3u32;

    // Outer sky-blue glow aura when hovered or primary default button.
    if !disabled && (hovered || primary) && !pressed {
        let glow_col = if hovered { 0x5238_B6FF } else { 0x383C_9EFF };
        canvas.fill_rounded_rect(rect.outset(1, 1), radius + 1, glow_col);
    }

    let (top0, top1, bot0, bot1, border, inner_hi, text_col) = if disabled {
        (
            0xFFF2_F4F7,
            0xFFE9_ECEF,
            0xFFE2_E5E9,
            0xFFE8_EBEE,
            0xFFB8_C0CA,
            0x80FF_FFFF,
            0xFF8C_96A4,
        )
    } else if pressed {
        (
            0xFFE5_F4FC,
            0xFFC4_E5F6,
            0xFF98_D1EF,
            0xFF68_B3DB,
            0xFF2C_628B,
            0x60A0_D8F8,
            0xFF0A_1A28,
        )
    } else if hovered {
        (
            0xFFEAF6FD,
            0xFFD9_F0FC,
            0xFFBE_E6FD,
            0xFFA7_D9F5,
            0xFF3C_7FB1,
            0xD0FF_FFFF,
            0xFF0A_1A2A,
        )
    } else if primary {
        (
            0xFFE6_F4FE,
            0xFFCC_E8FA,
            0xFF9E_D3F4,
            0xFF7A_C0EE,
            0xFF2B_72A8,
            0xD8FF_FFFF,
            0xFF0A_1828,
        )
    } else {
        // Standard crisp Vista/7 silver-white two-tone split button
        (
            0xFFF6_F8FA,
            0xFFEA_EEF3,
            0xFFDC_E1E8,
            0xFFCF_D6E0,
            0xFF70_7882,
            0xD0FF_FFFF,
            0xFF14_1C28,
        )
    };

    let split_h = (rect.h * 48 / 100).max(1);
    let top_rect = Rect::new(rect.x, rect.y, rect.w, split_h);
    let bot_rect = Rect::new(rect.x, rect.y + split_h as i32, rect.w, rect.h - split_h);

    canvas.fill_rounded_gradient_v_corners(top_rect, radius, radius, 0, 0, top0, top1);
    if !bot_rect.is_empty() {
        canvas.fill_rounded_gradient_v_corners(bot_rect, 0, 0, radius, radius, bot0, bot1);
    }

    // Crisp 1px bright inner bevel + outer border.
    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, radius.saturating_sub(1), inner_hi);
    }
    canvas.stroke_rounded_rect(rect, radius, border);

    // Centered label text.
    if !label.is_empty() {
        let size_px = 14u16;
        let (tw, th) = font.measure_str(size_px, label);
        let offset = if pressed && !disabled { 1 } else { 0 };
        let tx = rect.x + ((rect.w as i32 - tw as i32) / 2) + offset;
        let ty = rect.y + ((rect.h as i32 - th as i32) / 2) + offset;
        canvas.draw_text_clipped(font, size_px, rect.inset(4, 1), tx, ty, label, text_col);
    }
}

// ============================================================================
// Iconic Windows Vista/7 Glowing Emerald Glass Progress Bar
// ============================================================================

/// Draws the signature Windows Vista / Windows 7 glowing emerald-green glossy glass progress bar
/// with a traveling specular light pulse driven by `anim_tick`.
pub fn draw_aero_progress_bar(canvas: &mut Canvas<'_>, rect: Rect, percent: u8, anim_tick: u32) {
    if rect.w < 4 || rect.h < 4 {
        return;
    }
    let radius = 3u32;

    // 1. Recessed translucent metallic trough.
    let half_h = rect.h / 2;
    canvas.fill_rounded_gradient_v_corners(
        Rect::new(rect.x, rect.y, rect.w, half_h),
        radius,
        radius,
        0,
        0,
        0xFFE4_E8EE,
        0xFFD5_DBE3,
    );
    canvas.fill_rounded_gradient_v_corners(
        Rect::new(rect.x, rect.y + half_h as i32, rect.w, rect.h - half_h),
        0,
        0,
        radius,
        radius,
        0xFFC8_D0DA,
        0xFFDC_E2EA,
    );

    // 2. Emerald glowing fill.
    let inner = rect.inset(1, 1);
    let pct = percent.min(100) as u32;
    if pct > 0 && !inner.is_empty() {
        let fill_w = (inner.w * pct / 100).max(2).min(inner.w);
        let fill_rect = Rect::new(inner.x, inner.y, fill_w, inner.h);
        let split = (fill_rect.h * 45 / 100).max(1);

        // Two-tone iconic Windows 7 glossy emerald split
        let top_half = Rect::new(fill_rect.x, fill_rect.y, fill_rect.w, split);
        let bot_half = Rect::new(
            fill_rect.x,
            fill_rect.y + split as i32,
            fill_rect.w,
            fill_rect.h - split,
        );
        canvas.fill_gradient_v(top_half, 0xFFAC_F8B0, 0xFF5CE268);
        if !bot_half.is_empty() {
            canvas.fill_gradient_v(bot_half, 0xFF06_B025, 0xFF34_DA52);
        }

        // Traveling luminous specular glass pulse sweeping left-to-right!
        let pulse_w = (inner.w / 3).clamp(28, 84) as i32;
        let cycle = (fill_w as i32) + pulse_w * 2;
        let pulse_pos = ((anim_tick.wrapping_mul(3)) as i32 % cycle.max(1)) - pulse_w;
        let pulse_center = fill_rect.x + pulse_pos;

        canvas.with_clip(fill_rect, |c| {
            let half_p = (pulse_w / 2).max(1);
            for dx in -half_p..=half_p {
                let px = pulse_center + dx;
                if px < fill_rect.x || px >= fill_rect.right() {
                    continue;
                }
                let dist = dx.abs();
                let w = ((half_p - dist) * 145 / half_p) as u8;
                if w > 0 {
                    c.fill_rect_alpha(
                        Rect::new(px, fill_rect.y, 1, fill_rect.h),
                        argb(w, 230, 255, 240),
                    );
                }
            }
            // Crisp top specular glass catch-light + glowing leading edge.
            c.fill_rect_alpha(Rect::new(fill_rect.x, fill_rect.y, fill_rect.w, 1), 0xB0FF_FFFF);
            if fill_rect.w >= 2 {
                c.fill_rect_alpha(
                    Rect::new(fill_rect.right() - 2, fill_rect.y, 2, fill_rect.h),
                    0x68C8_FFD8,
                );
            }
        });
    }

    // 3. Outer subtle border + top inner shadow bevel.
    canvas.stroke_rounded_rect(rect, radius, 0xFF98_A4B4);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, radius.saturating_sub(1), 0x48FF_FFFF);
    }
}

// ============================================================================
// Checkbox, Text Input (with Blinking Caret & Korean IME Preedit), List Row
// ============================================================================

/// Draws a Vista/7 Aero checkbox with glossy recessed box, hover aura, anti-aliased checkmark, and label.
pub fn draw_aero_checkbox(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    label: &str,
    checked: bool,
    hovered: bool,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }
    let box_sz = 15u32;
    let by = rect.y + ((rect.h as i32 - box_sz as i32) / 2);
    let box_rect = Rect::new(rect.x, by, box_sz, box_sz);

    if hovered {
        canvas.fill_rounded_rect(box_rect.outset(1, 1), 3, 0x5038_B0FF);
    }
    canvas.fill_rounded_gradient_v(
        box_rect,
        2,
        if hovered { 0xFFEAF6FF } else { 0xFFFFFFFF },
        if hovered { 0xFFD0_EBFC } else { 0xFFE6_ECF4 },
    );
    canvas.stroke_rounded_rect(
        box_rect,
        2,
        if hovered || checked {
            0xFF2E_78B8
        } else {
            0xFF7B_8898
        },
    );

    if checked {
        let col = 0xFF14_5AA0;
        let x0 = box_rect.x + 3;
        let y0 = box_rect.y + 7;
        let xm = box_rect.x + 6;
        let ym = box_rect.y + 11;
        let x1 = box_rect.x + 12;
        let y1 = box_rect.y + 4;
        // Thick crisp anti-aliased checkmark
        canvas.draw_line(x0, y0, xm, ym, col);
        canvas.draw_line(x0, y0 + 1, xm, ym + 1, col);
        canvas.draw_line(xm, ym, x1, y1, col);
        canvas.draw_line(xm, ym + 1, x1, y1 + 1, col);
    }

    if !label.is_empty() {
        let size_px = 14u16;
        let (_, th) = font.measure_str(size_px, label);
        let tx = box_rect.right() + 8;
        let ty = rect.y + ((rect.h as i32 - th as i32) / 2);
        let clip = Rect::from_ltrb(tx, rect.y, rect.right(), rect.bottom());
        canvas.draw_text_clipped(font, size_px, clip, tx, ty, label, 0xFF14_1C28);
    }
}

/// Draws a Vista/7 Aero text input box supporting placeholder text, blinking vertical caret,
/// and Korean IME composition (`preedit`) highlight + underline.
#[allow(clippy::too_many_arguments)]
pub fn draw_aero_text_input(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    text: &str,
    preedit: Option<char>,
    placeholder: &str,
    focused: bool,
    cursor_visible: bool,
    font: &FontRenderer<'_>,
) {
    if rect.w < 6 || rect.h < 6 {
        return;
    }

    if focused {
        canvas.fill_rounded_rect(rect.outset(1, 1), 4, 0x4838_B0FF);
    }

    // Crisp white surface with subtle top inset shadow.
    canvas.fill_rounded_rect(rect, 3, 0xFFFF_FFFF);
    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.fill_rect_alpha(Rect::new(inner.x, inner.y, inner.w, 2), 0x1600_1838);
    }
    canvas.stroke_rounded_rect(
        rect,
        3,
        if focused { 0xFF3C_7FB1 } else { 0xFFAB_B6C4 },
    );

    let pad_x = 7i32;
    let content = rect.inset(pad_x, 2);
    if content.is_empty() {
        return;
    }

    let size_px = 14u16;
    let (_, line_h) = font.measure_str(size_px, "Ag한");
    let ty = rect.y + ((rect.h as i32 - line_h as i32) / 2);

    if text.is_empty() && preedit.is_none() {
        if !placeholder.is_empty() {
            canvas.draw_text_clipped(
                font,
                size_px,
                content,
                content.x,
                ty,
                placeholder,
                0xFF88_94A4,
            );
        }
        if focused && cursor_visible {
            let caret_h = line_h.min(content.h).max(12);
            let caret_y = rect.y + ((rect.h as i32 - caret_h as i32) / 2);
            canvas.fill_rect(Rect::new(content.x, caret_y, 1, caret_h), 0xFF14_1C28);
        }
        return;
    }

    // Measure text + optional IME preedit char so right end scrolls into view automatically.
    let (tw, _) = font.measure_str(size_px, text);
    let mut preedit_buf = [0u8; 4];
    let preedit_str = preedit.map(|c| c.encode_utf8(&mut preedit_buf) as &str);
    let pw = preedit_str.map(|s| font.measure_str(size_px, s).0).unwrap_or(0);
    let total_w = tw.saturating_add(pw);
    let scroll_x = if total_w + 3 > content.w {
        (total_w + 3 - content.w) as i32
    } else {
        0
    };

    let draw_x = content.x - scroll_x;
    canvas.with_clip(content, |c| {
        if !text.is_empty() {
            c.draw_text(font, size_px, draw_x, ty, text, 0xFF14_1C28);
        }
        let preedit_x = draw_x + tw as i32;
        if let Some(ps) = preedit_str {
            let hl_w = pw.max(8);
            let hl_rect = Rect::new(preedit_x, ty, hl_w, line_h.min(content.h));
            // Classic Windows Korean IME soft blue composition highlight + underline
            c.fill_rect_alpha(hl_rect, 0x4C33_99FF);
            c.draw_text(font, size_px, preedit_x, ty, ps, 0xFF0A_2448);
            c.fill_rect(
                Rect::new(preedit_x, (ty + line_h as i32 - 2).min(content.bottom() - 1), hl_w, 2),
                0xFF1D_70C4,
            );
        }
        if focused && cursor_visible {
            let caret_x = (preedit_x + pw as i32).min(content.right() - 1);
            let caret_h = line_h.min(content.h).max(12);
            let caret_y = rect.y + ((rect.h as i32 - caret_h as i32) / 2);
            c.fill_rect(Rect::new(caret_x, caret_y, 1, caret_h), 0xFF14_1C28);
        }
    });
}

/// Draws a Windows Vista/7 Explorer-style list row with glossy translucent sky-blue selection pill.
#[allow(clippy::too_many_arguments)]
pub fn draw_aero_list_row(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    title: &str,
    subtitle: Option<&str>,
    selected: bool,
    hovered: bool,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }

    if selected {
        canvas.fill_rounded_gradient_v(rect, 3, 0xFFE6_F4FF, 0xFFC2_E2FC);
        canvas.stroke_rounded_rect(rect, 3, 0xFF7D_B8E8);
        let inner = rect.inset(1, 1);
        if !inner.is_empty() {
            canvas.stroke_rounded_rect(inner, 2, 0x90FF_FFFF);
        }
    } else if hovered {
        canvas.fill_rounded_gradient_v(rect, 3, 0x90F4_FAFF, 0x90DE_F0FF);
        canvas.stroke_rounded_rect(rect, 3, 0xA0A4_CCE8);
    }

    let size_px = 14u16;
    let (_, th) = font.measure_str(size_px, "Ag한");
    let ty = rect.y + ((rect.h as i32 - th as i32) / 2);

    let mut right_limit = rect.right() - 8;
    if let Some(sub) = subtitle {
        if !sub.is_empty() {
            let (sw, _) = font.measure_str(size_px, sub);
            let sx = (rect.right() - 8 - sw as i32).max(rect.x + rect.w as i32 / 2);
            let sub_clip = Rect::from_ltrb(sx, rect.y, rect.right() - 4, rect.bottom());
            canvas.draw_text_clipped(font, size_px, sub_clip, sx, ty, sub, 0xFF52_6276);
            right_limit = sx - 8;
        }
    }

    if !title.is_empty() && right_limit > rect.x + 8 {
        let title_clip = Rect::from_ltrb(rect.x + 8, rect.y, right_limit, rect.bottom());
        canvas.draw_text_clipped(
            font,
            size_px,
            title_clip,
            rect.x + 8,
            ty,
            title,
            if selected { 0xFF0A_2442 } else { 0xFF14_1C28 },
        );
    }
}

// ============================================================================
// Tab, Slider, Panel Card
// ============================================================================

/// Draws a rounded-top Vista/7 Aero tab header.
pub fn draw_aero_tab(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    label: &str,
    active: bool,
    hovered: bool,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }
    let r = 4u32;
    if active {
        canvas.fill_rounded_gradient_v_corners(rect, r, r, 0, 0, 0xFFFF_FFFF, 0xFFF4_F7FB);
        canvas.stroke_rounded_rect_corners(rect, r, r, 0, 0, 0xFF8A_A2BC);
        // Bright Aero blue active accent strip across top
        canvas.fill_rect(
            Rect::new(rect.x + 2, rect.y + 1, rect.w.saturating_sub(4), 2),
            0xFF33_99FF,
        );
        // Seamless bottom blend into tab page
        canvas.fill_rect(
            Rect::new(rect.x + 1, rect.bottom() - 1, rect.w.saturating_sub(2), 1),
            0xFFF4_F7FB,
        );
    } else {
        let (t0, t1, border) = if hovered {
            (0xFFF0_F8FF, 0xFFD6_EBFC, 0xFF6A_A4D4)
        } else {
            (0xFFEA_EEF4, 0xFFD8_DFE8, 0xFFA2_AEB9)
        };
        let draw_r = Rect::new(rect.x, rect.y + 2, rect.w, rect.h.saturating_sub(2));
        canvas.fill_rounded_gradient_v_corners(draw_r, r, r, 0, 0, t0, t1);
        canvas.stroke_rounded_rect_corners(draw_r, r, r, 0, 0, border);
    }

    if !label.is_empty() {
        let size_px = 14u16;
        let (tw, th) = font.measure_str(size_px, label);
        let tx = rect.x + (rect.w as i32 - tw as i32) / 2;
        let ty = rect.y + (rect.h as i32 - th as i32) / 2 + if active { 1 } else { 2 };
        canvas.draw_text_clipped(
            font,
            size_px,
            rect.inset(4, 1),
            tx,
            ty,
            label,
            if active { 0xFF0E_2E54 } else { 0xFF36_4456 },
        );
    }
}

/// Draws a Windows Vista/7 horizontal Aero slider (`value` in `0..=100`).
pub fn draw_aero_slider(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    value: u8,
    hovered: bool,
    dragging: bool,
    accent: u32,
) {
    if rect.w < 16 || rect.h < 10 {
        return;
    }
    let val = value.min(100) as u32;
    let thumb_w = 12u32;
    let thumb_h = 18u32.min(rect.h);
    let track_x = rect.x + (thumb_w / 2) as i32;
    let track_w = rect.w.saturating_sub(thumb_w);
    let track_h = 5u32;
    let track_y = rect.y + (rect.h as i32 - track_h as i32) / 2;
    let track_rect = Rect::new(track_x, track_y, track_w, track_h);

    // Recessed track
    canvas.fill_rounded_gradient_v(track_rect, 2, 0xFFC6_D0DC, 0xFFE8_EEF4);
    canvas.stroke_rounded_rect(track_rect, 2, 0xFF94_A2B2);

    // Filled accent track
    let fill_w = (track_w * val) / 100;
    if fill_w > 0 {
        let acc = 0xFF00_0000 | (accent & 0x00FF_FFFF);
        let fill_rect = Rect::new(track_x + 1, track_y + 1, fill_w.saturating_sub(1).max(1), track_h - 2);
        canvas.fill_gradient_v(fill_rect, lighten(acc, 60), acc);
    }

    // Glossy Vista/7 slider thumb
    let thumb_cx = track_x + ((track_w * val) / 100) as i32;
    let thumb_rect = Rect::new(
        thumb_cx - (thumb_w / 2) as i32,
        rect.y + (rect.h as i32 - thumb_h as i32) / 2,
        thumb_w,
        thumb_h,
    );
    if hovered || dragging {
        canvas.fill_rounded_rect(thumb_rect.outset(1, 1), 4, 0x5438_B4FF);
    }
    let (t0, t1, border) = if dragging {
        (0xFFD0_EEFF, 0xFF68_B8E8, 0xFF1F_68A0)
    } else if hovered {
        (0xFFEC_F8FF, 0xFFAC_DDF8, 0xFF2F_7BB8)
    } else {
        (0xFFFF_FFFF, 0xFFD4_DCE6, 0xFF6E_7B8B)
    };
    canvas.fill_rounded_gradient_v(thumb_rect, 3, t0, t1);
    canvas.stroke_rounded_rect(thumb_rect, 3, border);
    let inner = thumb_rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, 2, 0xA8FF_FFFF);
    }
}

/// Draws a clean Windows Vista/7 Control Panel / Wizard card container with optional Aero blue title header.
/// Returns the inner content [`Rect`].
pub fn draw_aero_panel_card(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    title: Option<&str>,
    font: &FontRenderer<'_>,
) -> Rect {
    if rect.is_empty() {
        return Rect::EMPTY;
    }
    let r = 5u32;
    canvas.fill_rounded_gradient_v(rect, r, 0xFFFF_FFFF, 0xFFF4_F7FC);
    canvas.stroke_rounded_rect(rect, r, 0xFFC2_CEDC);
    let inner_rim = rect.inset(1, 1);
    if !inner_rim.is_empty() {
        canvas.stroke_rounded_rect(inner_rim, r.saturating_sub(1), 0xB8FF_FFFF);
    }

    let mut content = rect.inset(12, 10);
    if let Some(t) = title {
        if !t.is_empty() && content.h > 24 {
            let size_px = 14u16;
            let (_, th) = canvas.draw_text_clipped(
                font,
                size_px,
                content,
                content.x,
                content.y,
                t,
                0xFF0E_4A8A,
            );
            let div_y = content.y + th as i32 + 5;
            canvas.fill_gradient_h(
                Rect::new(content.x, div_y, content.w, 1),
                0xFFB8_CCE2,
                0x20B8_CCE2,
            );
            let used = (div_y - content.y + 8).max(0) as u32;
            content = Rect::new(
                content.x,
                content.y + used as i32,
                content.w,
                content.h.saturating_sub(used),
            );
        }
    }
    content
}

// ============================================================================
// Classic Windows Aero Cursor, Start Orb, Badge, and Separator
// ============================================================================

/// 12x19 pixel-crafted classic Windows Vista/7 Aero pointer arrow bitmap.
/// `0` = transparent, `1` = crisp dark charcoal outline, `2` = bright white fill, `3` = subtle ice-blue lower bevel.
const AERO_CURSOR_W: usize = 12;
const AERO_CURSOR_H: usize = 19;
const AERO_CURSOR_BITMAP: [&[u8; AERO_CURSOR_W]; AERO_CURSOR_H] = [
    b"1...........",
    b"11..........",
    b"121.........",
    b"1221........",
    b"12221.......",
    b"122221......",
    b"1222221.....",
    b"12222221....",
    b"122222221...",
    b"1222222221..",
    b"12222222221.",
    b"122223311111",
    b"12231231....",
    b"1231.1231...",
    b"131..1231...",
    b"11....1231..",
    b"1.....1231..",
    b".......131..",
    b".......11...",
];

/// Draws the crisp white Windows Vista/7 Aero pointer arrow with soft drop shadow at hotspot `(x, y)`.
pub fn draw_aero_cursor(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    // Pass 1: Soft translucent drop shadow offset (+1, +2) and (+2, +3)
    for (row_idx, row) in AERO_CURSOR_BITMAP.iter().enumerate() {
        for (col_idx, &cell) in row.iter().enumerate() {
            if cell != b'.' {
                canvas.put_pixel_alpha(x + col_idx as i32 + 2, y + row_idx as i32 + 3, 0x2400_0610);
                canvas.put_pixel_alpha(x + col_idx as i32 + 1, y + row_idx as i32 + 2, 0x4200_0814);
            }
        }
    }
    // Pass 2: Crisp dark outline + pure glossy white body
    for (row_idx, row) in AERO_CURSOR_BITMAP.iter().enumerate() {
        for (col_idx, &cell) in row.iter().enumerate() {
            let color = match cell {
                b'1' => 0xFF14_1A24,
                b'2' => 0xFFFF_FFFF,
                b'3' => 0xFFE4_F0FC,
                _ => continue,
            };
            canvas.put_pixel_alpha(x + col_idx as i32, y + row_idx as i32, color);
        }
    }
}

/// Draws the iconic glowing Windows 7 / Astralis Start Orb at center `(cx, cy)` with `radius`.
pub fn draw_aero_start_orb(
    canvas: &mut Canvas<'_>,
    cx: i32,
    cy: i32,
    radius: u32,
    hovered: bool,
    open: bool,
    theme: AeroThemeColor,
) {
    if radius < 6 {
        return;
    }
    let palette = AeroPalette::from_theme(theme);

    // Outer radiant aura when hovered or open
    if hovered || open {
        canvas.draw_circle_aa(cx, cy, radius + 3, with_alpha(palette.accent_light, 0x44));
        canvas.draw_circle_aa(cx, cy, radius + 1, with_alpha(palette.accent_light, 0x74));
    }

    // Deep glossy sphere base + luminous bottom inner glow
    let base_dark = darken(palette.accent, 115);
    let base_mid = if open || hovered {
        lighten(palette.accent, 35)
    } else {
        palette.accent
    };
    canvas.draw_circle_aa(cx, cy, radius, base_dark);
    canvas.draw_circle_aa(cx, cy + (radius as i32 / 5), radius.saturating_sub(2), with_alpha(base_mid, 0xC8));
    canvas.draw_circle_aa(
        cx,
        cy + (radius as i32 / 3),
        (radius * 2 / 3).max(2),
        with_alpha(palette.accent_light, 0x98),
    );

    // Glossy upper glass dome highlight
    let dome_r = (radius * 2 / 3).max(3);
    canvas.draw_circle_aa(cx, cy - (radius as i32 / 3), dome_r, 0x62FF_FFFF);

    // Astralis 4-point celestial star emblem in crisp pure white!
    let arm = (radius * 55 / 100).max(4) as i32;
    let diag = (arm * 45 / 100).max(2);
    canvas.draw_line(cx, cy - arm, cx, cy + arm, 0xFFFF_FFFF);
    canvas.draw_line(cx - 1, cy - arm + 2, cx - 1, cy + arm - 2, 0xB8E0_F6FF);
    canvas.draw_line(cx + 1, cy - arm + 2, cx + 1, cy + arm - 2, 0xB8E0_F6FF);
    canvas.draw_line(cx - arm, cy, cx + arm, cy, 0xFFFF_FFFF);
    canvas.draw_line(cx - arm + 2, cy - 1, cx + arm - 2, cy - 1, 0xB8E0_F6FF);
    canvas.draw_line(cx - arm + 2, cy + 1, cx + arm - 2, cy + 1, 0xB8E0_F6FF);
    canvas.draw_line(cx - diag, cy - diag, cx + diag, cy + diag, 0xCCFF_FFFF);
    canvas.draw_line(cx + diag, cy - diag, cx - diag, cy + diag, 0xCCFF_FFFF);
    canvas.draw_circle_aa(cx, cy, 2, 0xFFFF_FFFF);

    // Crisp metallic glass rim
    canvas.stroke_circle_aa(cx, cy, radius, 0xD00A_1828);
    if radius > 2 {
        canvas.stroke_circle_aa(cx, cy, radius - 1, 0xA8FF_FFFF);
    }
}

/// Draws a compact glossy Aero pill badge (ideal for IME `한`/`EN` indicator, status tags, version pills).
pub fn draw_aero_badge(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    text: &str,
    bg_argb: u32,
    fg_argb: u32,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }
    let r = (rect.h / 2).min(6);
    canvas.fill_rounded_gradient_v(rect, r, lighten(bg_argb, 38), bg_argb);
    canvas.stroke_rounded_rect(rect, r, darken(bg_argb, 48));
    if !text.is_empty() {
        let size_px = 12u16;
        let (tw, th) = font.measure_str(size_px, text);
        let tx = rect.x + (rect.w as i32 - tw as i32) / 2;
        let ty = rect.y + (rect.h as i32 - th as i32) / 2;
        canvas.draw_text_clipped(font, size_px, rect.inset(2, 0), tx, ty, text, fg_argb);
    }
}

/// Draws a classic Vista/7 dual-line etched glass separator (1px dark + 1px bright highlight).
pub fn draw_aero_separator(canvas: &mut Canvas<'_>, x: i32, y: i32, len: u32, vertical: bool) {
    if len == 0 {
        return;
    }
    if vertical {
        canvas.fill_rect_alpha(Rect::new(x, y, 1, len), 0x4010_2034);
        canvas.fill_rect_alpha(Rect::new(x + 1, y, 1, len), 0x60FF_FFFF);
    } else {
        canvas.fill_rect_alpha(Rect::new(x, y, len, 1), 0x4010_2034);
        canvas.fill_rect_alpha(Rect::new(x, y + 1, len, 1), 0x60FF_FFFF);
    }
}
