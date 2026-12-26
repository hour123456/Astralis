//! Shared formatting utilities, double-click tracking, and procedural 16x16 Aero icons
//! used across the built-in Astralis OS applications.

use alloc::format;
use alloc::string::String;
use aero_wm::{Canvas, Rect};
use astralis_abi::{slot_name, Language};

/// Formats a byte count into a clean human-readable string (`B`, `KiB`, `MiB`, `GiB`)
/// using pure integer arithmetic (zero floating-point instructions).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;

    if bytes >= GIB {
        let whole = bytes / GIB;
        let tenths = ((bytes % GIB) * 10) / GIB;
        if tenths == 0 {
            format!("{} GiB", whole)
        } else {
            format!("{}.{} GiB", whole, tenths)
        }
    } else if bytes >= MIB {
        let whole = bytes / MIB;
        let tenths = ((bytes % MIB) * 10) / MIB;
        if tenths == 0 {
            format!("{} MiB", whole)
        } else {
            format!("{}.{} MiB", whole, tenths)
        }
    } else if bytes >= KIB {
        let whole = bytes / KIB;
        let tenths = ((bytes % KIB) * 10) / KIB;
        if tenths == 0 {
            format!("{} KiB", whole)
        } else {
            format!("{}.{} KiB", whole, tenths)
        }
    } else {
        format!("{} B", bytes)
    }
}

/// Formats an IPv4 address (`[u8; 4]`) as dotted decimal (`a.b.c.d`).
pub fn format_ipv4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// Formats a 6-byte MAC address as colon-separated lowercase hex.
pub fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Formats an uptime duration in ticks (assuming ~60Hz or ms-scaled ticks, treating `ticks`
/// cleanly as seconds when converted from 10ms/60Hz; accepts total seconds).
pub fn format_uptime_secs(total_secs: u64, lang: Language) -> String {
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    match lang {
        Language::Korean => {
            if days > 0 {
                format!("{}일 {:02}:{:02}:{:02}", days, hours, mins, secs)
            } else {
                format!("{:02}:{:02}:{:02}", hours, mins, secs)
            }
        }
        Language::English => {
            if days > 0 {
                format!("{}d {:02}:{:02}:{:02}", days, hours, mins, secs)
            } else {
                format!("{:02}:{:02}:{:02}", hours, mins, secs)
            }
        }
    }
}

/// Formats an A/B boot slot identifier as `"SLOT_A"` or `"SLOT_B"`.
pub fn format_slot_label(slot: u8) -> &'static str {
    if slot_name(slot) == "B" {
        "SLOT_B"
    } else {
        "SLOT_A"
    }
}

/// Parses a dotted IPv4 address string (`"a.b.c.d"`) into `[u8; 4]`.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.trim().split('.');
    let a = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    let c = parts.next()?.parse::<u8>().ok()?;
    let d = parts.next()?.parse::<u8>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([a, b, c, d])
}

/// Lightweight double-click detector for list rows and drive cards.
#[derive(Debug, Clone, Copy, Default)]
pub struct DoubleClickTracker {
    last_item: Option<usize>,
    last_tick: u64,
}

impl DoubleClickTracker {
    /// Maximum tick delta between two clicks on the same item to count as a double-click.
    pub const WINDOW_TICKS: u64 = 500;

    pub const fn new() -> Self {
        Self {
            last_item: None,
            last_tick: 0,
        }
    }

    /// Records a click on `item` at `tick` and returns `true` if it forms a double-click.
    pub fn register(&mut self, item: usize, tick: u64) -> bool {
        let is_double = self.last_item == Some(item)
            && tick.saturating_sub(self.last_tick) <= Self::WINDOW_TICKS;
        if is_double {
            self.last_item = None;
            self.last_tick = 0;
        } else {
            self.last_item = Some(item);
            self.last_tick = tick;
        }
        is_double
    }

    pub fn reset(&mut self) {
        self.last_item = None;
    }
}

// ============================================================================
// Procedural 16x16 Windows 7 Aero Icons
// ============================================================================

/// Draws a classic golden Windows 7 Aero folder icon inside a 16x16 box at `(x, y)`.
pub fn draw_icon_folder(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    // Folder back tab
    canvas.fill_rounded_rect(Rect::new(x + 1, y + 2, 7, 4), 1, 0xFFE6_B43A);
    // Folder body
    canvas.fill_rounded_gradient_v(Rect::new(x + 1, y + 4, 14, 10), 2, 0xFFFF_DF78, 0xFFE4_A828);
    // Top specular lip
    canvas.fill_rect(Rect::new(x + 2, y + 5, 12, 1), 0xB8FF_FFFF);
    canvas.stroke_rounded_rect(Rect::new(x + 1, y + 4, 14, 10), 2, 0xFFB8_7C18);
}

/// Draws a crisp folded-corner document/file icon inside a 16x16 box at `(x, y)`.
pub fn draw_icon_file(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    let page = Rect::new(x + 2, y + 1, 12, 14);
    canvas.fill_rounded_gradient_v(page, 1, 0xFFFF_FFFF, 0xFFE6_EEF8);
    canvas.stroke_rounded_rect(page, 1, 0xFF7B_92AE);
    // Folded top-right corner accent
    canvas.fill_rect(Rect::new(x + 10, y + 2, 3, 3), 0xFFC2_D4EA);
    // Subtle text lines on document
    canvas.fill_rect(Rect::new(x + 4, y + 6, 7, 1), 0xFF7A_90AC);
    canvas.fill_rect(Rect::new(x + 4, y + 9, 8, 1), 0xFF7A_90AC);
    canvas.fill_rect(Rect::new(x + 4, y + 12, 5, 1), 0xFF98_ACBE);
}

/// Draws a glossy metallic Windows 7 hard drive / volume icon at `(x, y)` (16x16).
pub fn draw_icon_drive(canvas: &mut Canvas<'_>, x: i32, y: i32, accent: u32) {
    let body = Rect::new(x + 1, y + 4, 14, 9);
    canvas.fill_rounded_gradient_v(body, 2, 0xFFF2_F6FA, 0xFFB8_C6D6);
    canvas.stroke_rounded_rect(body, 2, 0xFF56_687C);
    // Front bezel strip & glowing activity LED
    canvas.fill_rect(Rect::new(x + 2, y + 9, 12, 3), 0xFF6A_7C90);
    canvas.fill_rect(Rect::new(x + 10, y + 10, 3, 1), accent);
}

/// Draws a miniature processor chip icon at `(x, y)` (16x16).
pub fn draw_icon_cpu(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    // Pins
    for i in 0..3 {
        let off = 4 + i * 3;
        canvas.fill_rect(Rect::new(x + off, y + 1, 1, 2), 0xFFD4_A634);
        canvas.fill_rect(Rect::new(x + off, y + 13, 1, 2), 0xFFD4_A634);
        canvas.fill_rect(Rect::new(x + 1, y + off, 2, 1), 0xFFD4_A634);
        canvas.fill_rect(Rect::new(x + 13, y + off, 2, 1), 0xFFD4_A634);
    }
    let die = Rect::new(x + 3, y + 3, 10, 10);
    canvas.fill_rounded_gradient_v(die, 2, 0xFF28_8A64, 0xFF14_5842);
    canvas.stroke_rounded_rect(die, 2, 0xFF0E_3B2C);
    canvas.fill_rect(Rect::new(x + 5, y + 5, 6, 6), 0xFFC8_D8E4);
}

/// Draws a DDR memory DIMM module icon at `(x, y)` (16x16).
pub fn draw_icon_memory(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    let pcb = Rect::new(x + 1, y + 4, 14, 8);
    canvas.fill_rounded_rect(pcb, 1, 0xFF1E_7E46);
    canvas.stroke_rect(pcb, 0xFF0F_4A28);
    // Black DRAM ICs
    for i in 0..3 {
        canvas.fill_rect(Rect::new(x + 3 + i * 4, y + 6, 3, 4), 0xFF20_2830);
    }
    // Gold edge contacts
    canvas.fill_rect(Rect::new(x + 2, y + 11, 12, 1), 0xFFE6_B834);
}

/// Draws a display/GPU monitor icon at `(x, y)` (16x16).
pub fn draw_icon_gpu(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    let screen = Rect::new(x + 1, y + 2, 14, 10);
    canvas.fill_rounded_rect(screen, 2, 0xFF22_3246);
    canvas.fill_gradient_v(Rect::new(x + 2, y + 3, 12, 8), 0xFF42_B6F5, 0xFF1A_5A9A);
    canvas.stroke_rounded_rect(screen, 2, 0xFF16_2434);
    canvas.fill_rect(Rect::new(x + 6, y + 12, 4, 2), 0xFF56_687C);
    canvas.fill_rect(Rect::new(x + 4, y + 14, 8, 1), 0xFF44_5466);
}

/// Draws a network adapter icon at `(x, y)` (16x16).
pub fn draw_icon_network(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    canvas.fill_rounded_gradient_v(Rect::new(x + 2, y + 2, 12, 9), 2, 0xFF58_B8F2, 0xFF1E_6CB8);
    canvas.stroke_rounded_rect(Rect::new(x + 2, y + 2, 12, 9), 2, 0xFF14_4478);
    canvas.fill_rect(Rect::new(x + 4, y + 4, 8, 5), 0xFFD4_F0FF);
    canvas.fill_rect(Rect::new(x + 7, y + 11, 2, 2), 0xFF44_5A70);
    canvas.fill_rect(Rect::new(x + 3, y + 13, 10, 2), 0xFF22_A854);
}

/// Draws an audio/speaker controller icon at `(x, y)` (16x16).
pub fn draw_icon_audio(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    canvas.fill_rect(Rect::new(x + 2, y + 6, 4, 5), 0xFF3A_5470);
    canvas.draw_line(x + 6, y + 6, x + 10, y + 3, 0xFF26_405C);
    canvas.draw_line(x + 6, y + 10, x + 10, y + 13, 0xFF26_405C);
    canvas.fill_rect(Rect::new(x + 6, y + 5, 4, 7), 0xFF58_82AA);
    // Sound wave arcs
    canvas.fill_rect(Rect::new(x + 12, y + 6, 1, 5), 0xFF28_98E8);
    canvas.fill_rect(Rect::new(x + 14, y + 4, 1, 9), 0xFF58_B8F8);
}

/// Draws a motherboard / PCIe system device icon at `(x, y)` (16x16).
pub fn draw_icon_pci(canvas: &mut Canvas<'_>, x: i32, y: i32) {
    let board = Rect::new(x + 1, y + 2, 14, 12);
    canvas.fill_rounded_gradient_v(board, 2, 0xFF2C_6A98, 0xFF18_4268);
    canvas.stroke_rounded_rect(board, 2, 0xFF10_2B46);
    canvas.fill_rect(Rect::new(x + 3, y + 4, 5, 5), 0xFF22_2C38);
    canvas.fill_rect(Rect::new(x + 10, y + 4, 3, 2), 0xFFD4_E6F4);
    canvas.fill_rect(Rect::new(x + 10, y + 8, 3, 4), 0xFFE6_C248);
    canvas.fill_rect(Rect::new(x + 3, y + 11, 5, 1), 0xFFE6_C248);
}

/// Draws an authentic Windows 7 Aero Update shield icon (`w x h`, ideally 32x36) in `color`.
pub fn draw_update_shield(canvas: &mut Canvas<'_>, rect: Rect, base_color: u32, check_or_bang: char) {
    if rect.w < 12 || rect.h < 14 {
        return;
    }
    let cx = rect.x + (rect.w as i32) / 2;
    let top_h = (rect.h * 55) / 100;
    let top_rect = Rect::new(rect.x, rect.y, rect.w, top_h);
    let hi = aero_wm::lighten(base_color, 72);
    let lo = aero_wm::darken(base_color, 44);

    // Upper shield body
    canvas.fill_rounded_gradient_v_corners(top_rect, 4, 4, 0, 0, hi, base_color);

    // Lower tapered shield point
    let lower_start = rect.y + top_h as i32;
    let lower_h = rect.h.saturating_sub(top_h).max(1);
    for dy in 0..lower_h {
        let frac_w = rect.w.saturating_mul(lower_h - dy) / lower_h;
        let row_w = frac_w.max(2);
        let rx = cx - (row_w as i32) / 2;
        let col = aero_wm::lerp_color_frac(base_color, lo, dy, lower_h);
        canvas.fill_rect(Rect::new(rx, lower_start + dy as i32, row_w, 1), col);
    }

    // Glossy left-half Aero highlight
    canvas.fill_rect_alpha(
        Rect::new(rect.x + 2, rect.y + 2, (rect.w / 2).saturating_sub(2), top_h.saturating_sub(2)),
        0x44FF_FFFF,
    );

    // Subtle crisp metallic border along top & sides
    canvas.stroke_rounded_rect_corners(top_rect, 4, 4, 0, 0, aero_wm::darken(base_color, 70));

    // Emblem glyph inside shield
    let gy = rect.y + (rect.h as i32) * 44 / 100;
    match check_or_bang {
        'v' => {
            canvas.draw_line(cx - 6, gy, cx - 1, gy + 5, 0xFFFF_FFFF);
            canvas.draw_line(cx - 6, gy + 1, cx - 1, gy + 6, 0xFFFF_FFFF);
            canvas.draw_line(cx - 1, gy + 5, cx + 7, gy - 4, 0xFFFF_FFFF);
            canvas.draw_line(cx - 1, gy + 6, cx + 7, gy - 3, 0xFFFF_FFFF);
        }
        '!' => {
            canvas.fill_rect(Rect::new(cx - 1, gy - 6, 3, 8), 0xFFFF_FFFF);
            canvas.fill_rect(Rect::new(cx - 1, gy + 4, 3, 3), 0xFFFF_FFFF);
        }
        'x' => {
            canvas.draw_line(cx - 5, gy - 5, cx + 5, gy + 5, 0xFFFF_FFFF);
            canvas.draw_line(cx - 4, gy - 5, cx + 6, gy + 5, 0xFFFF_FFFF);
            canvas.draw_line(cx + 5, gy - 5, cx - 5, gy + 5, 0xFFFF_FFFF);
            canvas.draw_line(cx + 6, gy - 5, cx - 4, gy + 5, 0xFFFF_FFFF);
        }
        _ => {
            // Circular sync dot
            canvas.stroke_circle_aa(cx, gy, 5, 0xFFFF_FFFF);
            canvas.draw_circle_aa(cx, gy, 2, 0xFFFF_FFFF);
        }
    }
}
