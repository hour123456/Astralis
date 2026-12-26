//! Crisp procedural Windows Vista / Windows 7 Aero-style icons drawn directly on `Canvas`
//! using 100% integer math and zero external image assets.

use aero_wm::{
    argb, darken, lighten, with_alpha, AeroPalette, Canvas, Rect,
};
use astralis_abi::AeroThemeColor;

use crate::types::DesktopAppId;

/// Draws a crisp procedural glossy Aero icon for `app` scaled cleanly inside `rect`
/// (works sharply at 16x16, 20x20, 24x24, 28x28, 32x32, and larger).
pub fn draw_app_icon(canvas: &mut Canvas<'_>, app: DesktopAppId, rect: Rect) {
    if rect.w < 8 || rect.h < 8 {
        return;
    }
    // Keep square aspect centered within `rect`.
    let sz = rect.w.min(rect.h);
    let sq = Rect::new(
        rect.x + ((rect.w - sz) / 2) as i32,
        rect.y + ((rect.h - sz) / 2) as i32,
        sz,
        sz,
    );

    match app {
        DesktopAppId::Explorer => draw_explorer_icon(canvas, sq),
        DesktopAppId::Terminal => draw_terminal_icon(canvas, sq),
        DesktopAppId::TaskManager => draw_task_manager_icon(canvas, sq),
        DesktopAppId::DeviceManager => draw_device_manager_icon(canvas, sq),
        DesktopAppId::ControlPanel => draw_control_panel_icon(canvas, sq),
        DesktopAppId::AutoUpdate => draw_auto_update_icon(canvas, sq),
        DesktopAppId::Notepad => draw_notepad_icon(canvas, sq),
        DesktopAppId::Calculator => draw_calculator_icon(canvas, sq),
    }
}

/// Scales coordinate `v` designed on a 32-pixel virtual grid into `sq`.
#[inline]
const fn sx(sq: Rect, v: i32) -> i32 {
    sq.x + (v * sq.w as i32) / 32
}

#[inline]
const fn sy(sq: Rect, v: i32) -> i32 {
    sq.y + (v * sq.h as i32) / 32
}

#[inline]
const fn sw(sq: Rect, v: u32) -> u32 {
    let out = (v * sq.w + 16) / 32;
    if out == 0 && v > 0 { 1 } else { out }
}

#[inline]
const fn sh(sq: Rect, v: u32) -> u32 {
    let out = (v * sq.h + 16) / 32;
    if out == 0 && v > 0 { 1 } else { out }
}

/// Iconic Vista/7 golden Manila folder with peeking crisp white documents & glossy lip.
fn draw_explorer_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let r = (sq.w / 10).max(2);
    // Soft ground shadow
    canvas.fill_rounded_rect(
        Rect::new(sx(sq, 3), sy(sq, 26), sw(sq, 26), sh(sq, 4)),
        2,
        0x4800_0814,
    );
    // Rear folder tab & backplate
    let tab = Rect::new(sx(sq, 3), sy(sq, 5), sw(sq, 12), sh(sq, 6));
    canvas.fill_rounded_rect_top(tab, r, 0xFFD9_9B26);
    let back = Rect::new(sx(sq, 3), sy(sq, 8), sw(sq, 26), sh(sq, 19));
    canvas.fill_rounded_gradient_v(back, r, 0xFFE6_AC30, 0xFFC2_8418);
    canvas.stroke_rounded_rect(back, r, 0xFF9A_6610);

    // Peeking white glossy document sheets inside the folder
    let paper = Rect::new(sx(sq, 6), sy(sq, 10), sw(sq, 20), sh(sq, 9));
    canvas.fill_rounded_rect(paper, 1, 0xFFFA_FCFF);
    canvas.stroke_rect(paper, 0xFFA4_B8CC);
    if sq.w >= 20 {
        canvas.fill_rect(
            Rect::new(sx(sq, 8), sy(sq, 12), sw(sq, 14), 1),
            0xFF88_B0D8,
        );
    }

    // Translucent glossy golden front flap
    let front = Rect::new(sx(sq, 2), sy(sq, 13), sw(sq, 28), sh(sq, 15));
    canvas.fill_rounded_gradient_v(front, r, 0xFFFF_E886, 0xFFE5_9F1C);
    // Top specular glass catch-light
    let gloss = Rect::new(sx(sq, 3), sy(sq, 14), sw(sq, 26), sh(sq, 5));
    canvas.fill_rounded_gradient_v(gloss, r.saturating_sub(1), 0x8CFF_FFFF, 0x10FF_FFFF);
    canvas.stroke_rounded_rect(front, r, 0xFFA4_6A10);
    // Subtle Vista blue shelf bar accent near bottom
    if sq.w >= 20 {
        canvas.fill_rect_alpha(
            Rect::new(sx(sq, 4), sy(sq, 25), sw(sq, 24), sh(sq, 2)),
            0x782E_90E0,
        );
    }
}

/// Deep dark-glass Aero Terminal window with sky-blue header strip and glowing emerald `>_`.
fn draw_terminal_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let r = (sq.w / 9).max(2);
    let body = Rect::new(sx(sq, 2), sy(sq, 4), sw(sq, 28), sh(sq, 24));
    // Drop shadow
    canvas.fill_rounded_rect(body.translate(1, 2), r, 0x5200_0814);
    // Dark obsidian shell body
    canvas.fill_rounded_gradient_v(body, r, 0xFF1A_2836, 0xFF0A_121A);
    // Glossy Aero sky-blue titlebar strip
    let title = Rect::new(body.x, body.y, body.w, sh(sq, 7));
    canvas.fill_rounded_gradient_v_corners(title, r, r, 0, 0, 0xFF8C_D6FF, 0xFF28_78C0);
    // Tiny ruby close dot on right of titlebar
    if sq.w >= 20 {
        canvas.fill_rect(
            Rect::new(title.right() - sw(sq, 5) as i32, title.y + 2, sw(sq, 3), sh(sq, 3)),
            0xFFE8_483C,
        );
    }
    canvas.stroke_rounded_rect(body, r, 0xFF3E_5872);
    let inner = body.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, r.saturating_sub(1), 0x48FF_FFFF);
    }

    // Glowing emerald `>` prompt chevron
    let prompt_col = 0xFF42_F898;
    let x0 = sx(sq, 7);
    let x1 = sx(sq, 13);
    let y0 = sy(sq, 14);
    let ym = sy(sq, 18);
    let y1 = sy(sq, 22);
    canvas.draw_line(x0, y0, x1, ym, prompt_col);
    canvas.draw_line(x0 + 1, y0, x1 + 1, ym, prompt_col);
    canvas.draw_line(x1, ym, x0, y1, prompt_col);
    canvas.draw_line(x1 + 1, ym, x0 + 1, y1, prompt_col);

    // Bright cyan underscore cursor `_`
    canvas.fill_rect(
        Rect::new(sx(sq, 16), sy(sq, 21), sw(sq, 8), sh(sq, 2).max(2)),
        0xFF70_E8FF,
    );
}

/// Windows 7 Task Manager dark-green performance monitor with glowing lime ECG waveform.
fn draw_task_manager_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let r = (sq.w / 10).max(2);
    let frame = Rect::new(sx(sq, 2), sy(sq, 4), sw(sq, 28), sh(sq, 22));
    // Stand base
    canvas.fill_rect(
        Rect::new(sx(sq, 12), sy(sq, 26), sw(sq, 8), sh(sq, 2)),
        0xFF68_7A8E,
    );
    canvas.fill_rounded_rect(
        Rect::new(sx(sq, 8), sy(sq, 27), sw(sq, 16), sh(sq, 3)),
        1,
        0xFF8E_A0B4,
    );

    // Glossy metallic monitor bezel
    canvas.fill_rounded_gradient_v(frame, r, 0xFFE0_ECFA, 0xFF76_8CA4);
    canvas.stroke_rounded_rect(frame, r, 0xFF34_485E);

    // Dark emerald grid screen
    let screen = frame.inset(2, 2);
    if !screen.is_empty() {
        canvas.fill_rect(screen, 0xFF07_2012);
        // Subtle green grid lines
        let grid_col = 0x5018_6834;
        if screen.w >= 12 {
            let step_x = (screen.w / 4).max(3) as i32;
            let mut gx = screen.x + step_x;
            while gx < screen.right() {
                canvas.fill_rect_alpha(Rect::new(gx, screen.y, 1, screen.h), grid_col);
                gx += step_x;
            }
            let step_y = (screen.h / 3).max(3) as i32;
            let mut gy = screen.y + step_y;
            while gy < screen.bottom() {
                canvas.fill_rect_alpha(Rect::new(screen.x, gy, screen.w, 1), grid_col);
                gy += step_y;
            }
        }
        // Vivid glowing lime-green ECG waveform
        let pts = [
            (sx(sq, 5), sy(sq, 19)),
            (sx(sq, 10), sy(sq, 19)),
            (sx(sq, 13), sy(sq, 11)),
            (sx(sq, 16), sy(sq, 21)),
            (sx(sq, 20), sy(sq, 13)),
            (sx(sq, 23), sy(sq, 17)),
            (sx(sq, 27), sy(sq, 16)),
        ];
        for win in pts.windows(2) {
            let (ax, ay) = win[0];
            let (bx, by) = win[1];
            canvas.draw_line(ax, ay + 1, bx, by + 1, 0x6010_C840);
            canvas.draw_line(ax, ay, bx, by, 0xFF44_FF7C);
        }
        // Subtle diagonal screen glass sheen
        canvas.fill_rect_alpha(
            Rect::new(screen.x, screen.y, screen.w, screen.h / 3),
            0x20FF_FFFF,
        );
    }
}

/// Silicon microchip IC package with bright golden pins on all 4 sides and green status LED.
fn draw_device_manager_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let r = (sq.w / 10).max(2);
    let pin_col = 0xFFF2_C444;
    let pin_len = sh(sq, 4).max(2);
    let pin_thick = sw(sq, 2).max(1);

    // Golden pins along top, bottom, left, right
    for idx in 0..4i32 {
        let off = 8 + idx * 5;
        // Top pins
        canvas.fill_rect(Rect::new(sx(sq, off), sy(sq, 2), pin_thick, pin_len), pin_col);
        // Bottom pins
        canvas.fill_rect(Rect::new(sx(sq, off), sy(sq, 26), pin_thick, pin_len), pin_col);
        // Left pins
        canvas.fill_rect(Rect::new(sx(sq, 2), sy(sq, off), pin_len, pin_thick), pin_col);
        // Right pins
        canvas.fill_rect(Rect::new(sx(sq, 26), sy(sq, off), pin_len, pin_thick), pin_col);
    }

    // PCB / IC dark teal-graphite package
    let body = Rect::new(sx(sq, 6), sy(sq, 6), sw(sq, 20), sh(sq, 20));
    canvas.fill_rounded_rect(body.translate(1, 1), r, 0x4800_0814);
    canvas.fill_rounded_gradient_v(body, r, 0xFF3E_6278, 0xFF1A_2D3C);
    canvas.stroke_rounded_rect(body, r, 0xFF88_B8D4);

    // Inner metallic silicon die with specular sheen
    let die = body.inset(sw(sq, 4) as i32, sh(sq, 4) as i32);
    if !die.is_empty() {
        canvas.fill_rounded_gradient_v(die, 1, 0xFF8C_D8EE, 0xFF28_729C);
        canvas.stroke_rect(die, 0xCCFF_FFFF);
    }
    // Tiny emerald power/ready LED in bottom-right corner of chip
    canvas.draw_circle_aa(sx(sq, 22), sy(sq, 22), (sq.w / 14).max(1), 0xFF3C_FF84);
}

/// Glossy Aero steel-blue precision gear wheel with luminous cyan inner hub.
fn draw_control_panel_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let cx = sq.x + (sq.w as i32) / 2;
    let cy = sq.y + (sq.h as i32) / 2;
    let outer_r = (sq.w * 11 / 32).max(4);
    let inner_r = (sq.w * 5 / 32).max(2);
    let tooth_r = (sq.w * 3 / 32).max(2);
    let ring_dist = (sq.w * 12 / 32) as i32;
    let diag_dist = (ring_dist * 707) / 1000;

    // 8 gear teeth around circumference (cardinal + diagonal)
    let teeth = [
        (0, -ring_dist),
        (ring_dist, 0),
        (0, ring_dist),
        (-ring_dist, 0),
        (diag_dist, -diag_dist),
        (diag_dist, diag_dist),
        (-diag_dist, diag_dist),
        (-diag_dist, -diag_dist),
    ];
    for &(dx, dy) in &teeth {
        canvas.draw_circle_aa(cx + dx, cy + dy + 1, tooth_r, 0x4400_1020);
        canvas.draw_circle_aa(cx + dx, cy + dy, tooth_r, 0xFF3E_84C4);
    }

    // Glossy gear body
    canvas.draw_circle_aa(cx, cy + 1, outer_r, 0x4800_1020);
    canvas.draw_circle_aa(cx, cy, outer_r, 0xFF2B_6DB0);
    canvas.draw_circle_aa(cx, cy - 1, outer_r.saturating_sub(1), 0xCC70_C0F8);
    canvas.stroke_circle_aa(cx, cy, outer_r, 0xFF18_4272);

    // Bright specular upper crescent + inner hub cutout
    canvas.draw_circle_aa(cx, cy, inner_r + 1, 0xFFE8_F6FF);
    canvas.draw_circle_aa(cx, cy, inner_r, 0xFF15_3456);
    canvas.stroke_circle_aa(cx, cy, inner_r, 0xB8FF_FFFF);
}

/// Iconic Windows Update Aero glass shield with emerald/sapphire quadrants & crisp white check.
fn draw_auto_update_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let cx = sq.x + (sq.w as i32) / 2;
    // Draw sculpted shield via stacked horizontal tapered spans
    let top_y = sy(sq, 3);
    let mid_y = sy(sq, 17);
    let bot_y = sy(sq, 29);
    let half_w = (sw(sq, 12) as i32).max(4);

    for y in top_y..=bot_y {
        let span = if y <= mid_y {
            half_w
        } else {
            let rem = (bot_y - y).max(0);
            let total = (bot_y - mid_y).max(1);
            (half_w * rem) / total
        };
        if span <= 0 {
            continue;
        }
        // Subtle shadow
        canvas.fill_rect_alpha(
            Rect::new(cx - span + 1, y + 1, (span * 2) as u32, 1),
            0x3000_0A18,
        );
        // Left half: radiant sapphire; Right half: glowing emerald
        let left_col = if y < (top_y + mid_y) / 2 {
            0xFF5C_BEFF
        } else {
            0xFF1E_78D0
        };
        let right_col = if y < (top_y + mid_y) / 2 {
            0xFF64_E89C
        } else {
            0xFF1B_A658
        };
        canvas.fill_rect(Rect::new(cx - span, y, span as u32, 1), left_col);
        canvas.fill_rect(Rect::new(cx, y, span as u32, 1), right_col);
        // Top specular glass highlight
        if y < mid_y - 2 {
            canvas.fill_rect_alpha(
                Rect::new(cx - span + 1, y, ((span * 2) - 2).max(1) as u32, 1),
                0x3CFF_FFFF,
            );
        }
    }

    // Outer white rim lines on top & sides
    canvas.fill_rect_alpha(
        Rect::new(cx - half_w, top_y, (half_w * 2) as u32, 1),
        0xCCFF_FFFF,
    );

    // Crisp pure-white checkmark emblem in shield center
    let x0 = sx(sq, 10);
    let y0 = sy(sq, 15);
    let xm = sx(sq, 14);
    let ym = sy(sq, 20);
    let x1 = sx(sq, 22);
    let y1 = sy(sq, 10);
    canvas.draw_line(x0, y0 + 1, xm, ym + 1, 0x8008_2438);
    canvas.draw_line(xm, ym + 1, x1, y1 + 1, 0x8008_2438);
    canvas.draw_line(x0, y0, xm, ym, 0xFFFF_FFFF);
    canvas.draw_line(x0, y0 - 1, xm, ym - 1, 0xFFFF_FFFF);
    canvas.draw_line(xm, ym, x1, y1, 0xFFFF_FFFF);
    canvas.draw_line(xm, ym - 1, x1, y1 - 1, 0xFFFF_FFFF);
}

/// Classic Vista/7 spiral-bound white notepad with glossy sky-blue header & ruled lines.
fn draw_notepad_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let r = (sq.w / 10).max(2);
    let pad = Rect::new(sx(sq, 5), sy(sq, 4), sw(sq, 22), sh(sq, 25));
    canvas.fill_rounded_rect(pad.translate(1, 2), r, 0x4800_0814);
    canvas.fill_rounded_gradient_v(pad, r, 0xFFFF_FFFF, 0xFFE8_F0F8);
    // Glossy sky-blue spiral header
    let header = Rect::new(pad.x, pad.y, pad.w, sh(sq, 6));
    canvas.fill_rounded_gradient_v_corners(header, r, r, 0, 0, 0xFF6A_C2F8, 0xFF28_7CC4);
    canvas.stroke_rounded_rect(pad, r, 0xFF5A_7898);

    // Metallic spiral rings along top
    if sq.w >= 18 {
        for idx in 0..4i32 {
            let rx = sx(sq, 8 + idx * 5);
            canvas.fill_rect(Rect::new(rx, sy(sq, 2), sw(sq, 2).max(1), sh(sq, 4)), 0xFFD8_E4F0);
        }
    }

    // Ruled pale-blue text lines
    for row in 0..4i32 {
        let ly = sy(sq, 13 + row * 4);
        let lw = if row == 3 { sw(sq, 10) } else { sw(sq, 15) };
        canvas.fill_rect(Rect::new(sx(sq, 8), ly, lw, 1), 0xFF8A_ACD0);
    }

    // Slanted yellow pencil accent on right
    if sq.w >= 20 {
        let px0 = sx(sq, 20);
        let py0 = sy(sq, 24);
        let px1 = sx(sq, 28);
        let py1 = sy(sq, 14);
        canvas.draw_line(px0, py0, px1, py1, 0xFFF4_B820);
        canvas.draw_line(px0 + 1, py0, px1 + 1, py1, 0xFFFF_DC68);
        canvas.draw_line(px0 - 1, py0 + 1, px0, py0, 0xFF28_3444);
    }
}

/// Glossy Windows 7 metallic calculator with aqua LCD screen & 3x3 keypad.
fn draw_calculator_icon(canvas: &mut Canvas<'_>, sq: Rect) {
    let r = (sq.w / 9).max(2);
    let body = Rect::new(sx(sq, 5), sy(sq, 3), sw(sq, 22), sh(sq, 26));
    canvas.fill_rounded_rect(body.translate(1, 2), r, 0x4800_0814);
    canvas.fill_rounded_gradient_v(body, r, 0xFFE6_EEF6, 0xFF98_AEC4);
    canvas.stroke_rounded_rect(body, r, 0xFF42_5870);

    // Pale aqua-mint recessed LCD screen
    let lcd = Rect::new(sx(sq, 8), sy(sq, 6), sw(sq, 16), sh(sq, 6));
    canvas.fill_rounded_gradient_v(lcd, 1, 0xFFCA_ECE0, 0xFFE8_FAF4);
    canvas.stroke_rect(lcd, 0xFF66_8A86);

    // 3x3 glossy keypad grid
    for row in 0..3i32 {
        for col in 0..3i32 {
            let kx = sx(sq, 8 + col * 6);
            let ky = sy(sq, 14 + row * 4);
            let kw = sw(sq, 4).max(2);
            let kh = sh(sq, 3).max(2);
            let is_eq = row == 2 && col == 2;
            let fill = if is_eq { 0xFF2E_92E8 } else { 0xFFF4_F8FC };
            let border = if is_eq { 0xFF16_5C9E } else { 0xFF70_869C };
            canvas.fill_rect(Rect::new(kx, ky, kw, kh), fill);
            if kw >= 3 && kh >= 3 {
                canvas.stroke_rect(Rect::new(kx, ky, kw, kh), border);
            }
        }
    }
}

/// Draws the iconic Windows 7 frosted-glass glowing user avatar tile with radiant ring.
pub fn draw_user_avatar(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    theme: AeroThemeColor,
    hovered: bool,
) {
    if rect.w < 16 || rect.h < 16 {
        return;
    }
    let palette = AeroPalette::from_theme(theme);
    let r = (rect.w / 8).clamp(4, 10);

    // Radiant outer glass halo
    if hovered {
        canvas.fill_rounded_rect(rect.outset(4, 4), r + 3, with_alpha(palette.accent_light, 0x44));
    }
    canvas.fill_rounded_rect(rect.outset(2, 2), r + 2, 0x38FF_FFFF);

    // Frosted outer frame bezel (classic Windows 7 crystal tile)
    canvas.fill_rounded_gradient_v(rect, r, 0xD8EA_F6FF, 0xA84E_86B8);
    canvas.stroke_rounded_rect(rect, r, 0xE8FF_FFFF);
    let outer_rim = rect.outset(1, 1);
    canvas.stroke_rounded_rect(outer_rim, r + 1, 0xA010_2438);

    // Inner portrait canvas
    let pad = (rect.w / 10).max(3) as i32;
    let inner = rect.inset(pad, pad);
    if inner.is_empty() {
        return;
    }
    let ir = r.saturating_sub(2).max(2);
    canvas.fill_rounded_gradient_v(
        inner,
        ir,
        lighten(palette.accent, 60),
        darken(palette.accent, 70),
    );

    // Stylized glossy user silhouette (head + shoulders) clipped inside portrait
    let cx = inner.x + (inner.w as i32) / 2;
    let head_r = (inner.w * 20 / 100).max(4);
    let head_y = inner.y + (inner.h * 38 / 100) as i32;
    let shoulder_r = (inner.w * 38 / 100).max(7);
    let shoulder_y = inner.bottom() + (inner.h * 10 / 100) as i32;

    canvas.with_clip(inner, |c| {
        // Soft silhouette drop shadow
        c.draw_circle_aa(cx, shoulder_y + 1, shoulder_r, 0x4408_1828);
        c.draw_circle_aa(cx, head_y + 1, head_r, 0x4408_1828);
        // Glossy white/ice user figure
        c.draw_circle_aa(cx, shoulder_y, shoulder_r, 0xE8EC_F8FF);
        c.draw_circle_aa(cx, head_y, head_r, 0xF8FF_FFFF);
        // Diagonal glossy glass highlight across top of avatar
        let sheen = Rect::new(inner.x, inner.y, inner.w, inner.h * 42 / 100);
        c.fill_gradient_v(sheen, 0x52FF_FFFF, 0x06FF_FFFF);
    });
    canvas.stroke_rounded_rect(inner, ir, 0x8012_2C48);
}

/// Draws the System Tray Auto-Update Shield icon:
/// - Up to date: glossy emerald shield with white checkmark
/// - Update available: pulsing radiant amber/cyan shield with alert dot/arrow
pub fn draw_update_shield_icon(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    has_update: bool,
    tick: u64,
) {
    if rect.w < 10 || rect.h < 10 {
        return;
    }
    let cx = rect.x + (rect.w as i32) / 2;
    let cy = rect.y + (rect.h as i32) / 2;
    let half_w = ((rect.w.min(rect.h) * 38) / 100).max(4) as i32;
    let half_h = ((rect.w.min(rect.h) * 44) / 100).max(5) as i32;
    let top_y = cy - half_h;
    let mid_y = cy + 1;
    let bot_y = cy + half_h;

    if has_update {
        // Gentle breathing aura pulse (pure integer triangle wave)
        let phase = ((tick / 4) % 40) as i32;
        let pulse = if phase < 20 { phase } else { 40 - phase }; // 0..=20
        let aura_a = (45 + pulse * 4) as u8;
        canvas.draw_circle_aa(cx, cy, (half_w + 3) as u32, argb(aura_a, 255, 192, 48));
    }

    let (top_col, bot_col) = if has_update {
        (0xFFFF_D44C, 0xFFE6_8218)
    } else {
        (0xFF56_E88E, 0xFF14_9E4C)
    };

    for y in top_y..=bot_y {
        let span = if y <= mid_y {
            half_w
        } else {
            let rem = (bot_y - y).max(0);
            let total = (bot_y - mid_y).max(1);
            (half_w * rem) / total
        };
        if span <= 0 {
            continue;
        }
        let col = if y < cy { top_col } else { bot_col };
        canvas.fill_rect(Rect::new(cx - span, y, (span * 2) as u32, 1), col);
    }
    canvas.fill_rect_alpha(
        Rect::new(cx - half_w, top_y, (half_w * 2) as u32, 1),
        0xCCFF_FFFF,
    );

    if has_update {
        // Crisp white upward arrow / exclamation for available update
        canvas.fill_rect(Rect::new(cx, cy - 3, 2, 4), 0xFFFF_FFFF);
        canvas.fill_rect(Rect::new(cx, cy + 2, 2, 2), 0xFFFF_FFFF);
        // Tiny glowing cyan update notification badge dot at top-right
        canvas.draw_circle_aa(cx + half_w, top_y + 1, 3, 0xFF34_E0FF);
    } else {
        // Crisp white checkmark
        canvas.draw_line(cx - 3, cy, cx - 1, cy + 3, 0xFFFF_FFFF);
        canvas.draw_line(cx - 1, cy + 3, cx + 4, cy - 3, 0xFFFF_FFFF);
    }
}

/// Draws the Windows 7 System Tray network status icon (connected glow or offline red `✕`).
pub fn draw_network_icon(canvas: &mut Canvas<'_>, rect: Rect, connected: bool) {
    if rect.w < 10 || rect.h < 10 {
        return;
    }
    let cx = rect.x + (rect.w as i32) / 2;
    let cy = rect.y + (rect.h as i32) / 2;

    // Stylized Windows 7 mini monitor + signal bars
    let mon = Rect::new(cx - 7, cy - 6, 12, 9);
    canvas.fill_rounded_rect(mon, 1, 0xE8D8_E8F8);
    canvas.stroke_rect(mon, 0xFF28_425C);
    let scr = mon.inset(2, 2);
    canvas.fill_rect(
        scr,
        if connected { 0xFF2A_C4F8 } else { 0xFF56_6474 },
    );
    // Stand
    canvas.fill_rect(Rect::new(cx - 3, mon.bottom(), 4, 2), 0xFFD8_E4F0);
    canvas.fill_rect(Rect::new(cx - 5, mon.bottom() + 2, 8, 1), 0xFFD8_E4F0);

    if connected {
        // Bright emerald/cyan link bars on bottom-right
        canvas.fill_rect(Rect::new(cx + 3, cy + 2, 2, 3), 0xFF42_F898);
        canvas.fill_rect(Rect::new(cx + 6, cy - 1, 2, 6), 0xFF42_F898);
    } else {
        // Tiny red offline cross badge
        let bx = cx + 4;
        let by = cy + 3;
        canvas.draw_circle_aa(bx, by, 3, 0xFFE0_3434);
        canvas.draw_line(bx - 1, by - 1, bx + 1, by + 1, 0xFFFF_FFFF);
        canvas.draw_line(bx + 1, by - 1, bx - 1, by + 1, 0xFFFF_FFFF);
    }
}

/// Draws a classic IEC power symbol (open ring + vertical top stroke).
pub fn draw_power_icon(canvas: &mut Canvas<'_>, cx: i32, cy: i32, radius: u32, color: u32) {
    if radius < 3 {
        return;
    }
    canvas.stroke_circle_aa(cx, cy + 1, radius, color);
    // Carve small top gap by overdrawing or drawing the crisp vertical bar prominently
    let bar_h = (radius + 2).min(8);
    canvas.fill_rect(
        Rect::new(cx - 1, cy - radius as i32 - 1, 2, bar_h),
        color,
    );
}

/// Draws a crisp magnifying glass icon for the Start Menu live search box.
pub fn draw_search_magnifier(canvas: &mut Canvas<'_>, rect: Rect, color: u32) {
    if rect.w < 10 || rect.h < 10 {
        return;
    }
    let cx = rect.x + (rect.w as i32) / 2 + 1;
    let cy = rect.y + (rect.h as i32) / 2 - 1;
    let r = (rect.w.min(rect.h) / 4).clamp(3, 6);
    canvas.stroke_circle_aa(cx, cy, r, color);
    let hx0 = cx - r as i32 + 1;
    let hy0 = cy + r as i32 - 1;
    canvas.draw_line(hx0, hy0, hx0 - 4, hy0 + 4, color);
    canvas.draw_line(hx0 + 1, hy0, hx0 - 3, hy0 + 4, color);
}

/// Draws a crisp right-pointing login arrow (`→`) centered inside `rect`.
pub fn draw_right_arrow(canvas: &mut Canvas<'_>, rect: Rect, color: u32) {
    if rect.w < 8 || rect.h < 8 {
        return;
    }
    let cx = rect.x + (rect.w as i32) / 2;
    let cy = rect.y + (rect.h as i32) / 2;
    let half = (rect.w.min(rect.h) / 4).clamp(3, 6) as i32;
    // Shaft
    canvas.fill_rect(Rect::new(cx - half, cy - 1, (half * 2) as u32, 2), color);
    // Arrowhead
    canvas.draw_line(cx + half, cy, cx + 1, cy - half + 1, color);
    canvas.draw_line(cx + half - 1, cy, cx, cy - half + 1, color);
    canvas.draw_line(cx + half, cy, cx + 1, cy + half - 1, color);
    canvas.draw_line(cx + half - 1, cy, cx, cy + half - 1, color);
}

/// Draws a tiny crisp `✕` close glyph centered inside `rect` (used on Aero Peek preview cards).
pub fn draw_mini_close_x(canvas: &mut Canvas<'_>, rect: Rect, color: u32) {
    let cx = rect.x + (rect.w as i32) / 2;
    let cy = rect.y + (rect.h as i32) / 2;
    let arm = 3i32;
    canvas.draw_line(cx - arm, cy - arm, cx + arm, cy + arm, color);
    canvas.draw_line(cx - arm + 1, cy - arm, cx + arm + 1, cy + arm, color);
    canvas.draw_line(cx + arm, cy - arm, cx - arm, cy + arm, color);
    canvas.draw_line(cx + arm + 1, cy - arm, cx - arm + 1, cy + arm, color);
}
