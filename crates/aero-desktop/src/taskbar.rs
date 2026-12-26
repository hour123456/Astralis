//! 40px Glossy Windows 7 Aero Glass Taskbar (`Taskbar`), Astralis Start Orb,
//! Pinned/Running glass pills, Aero Peek hover preview cards with mini close `✕`,
//! System Tray (Update Shield, Network, `한`/`EN`, Clock, 12px Show Desktop strip),
//! and frosted-glass Aero Calendar Popup (`CalendarPopup`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use aero_wm::{
    darken, draw_aero_badge, draw_aero_glass_panel_ex, draw_aero_separator,
    draw_aero_start_orb, lighten, tr, with_alpha, AeroGlassOptions, AeroPalette, Canvas, Rect,
    TextKey, Window, WindowId, WindowState,
};
use astralis_abi::{AeroThemeColor, Language, SystemTime};
use astralis_font::FontRenderer;

use crate::icons::{
    draw_app_icon, draw_mini_close_x, draw_network_icon, draw_update_shield_icon,
};
use crate::types::{DesktopAppId, DesktopStatusInfo, TASKBAR_HEIGHT};

/// One pinned or running application slot rendered on the Aero Taskbar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskbarItem {
    pub app: DesktopAppId,
    pub windows: Vec<WindowId>,
    pub title: String,
    pub is_focused: bool,
    pub is_minimized: bool,
    pub is_pinned: bool,
    pub rect: Rect,
}

/// Active Aero Peek hover preview card geometry & target window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeroPeekState {
    pub app: DesktopAppId,
    pub win_id: WindowId,
    pub title: String,
    pub card_rect: Rect,
    pub preview_rect: Rect,
    pub close_rect: Rect,
    pub close_hovered: bool,
}

/// Full computed screen-space layout of the 40px Aero Taskbar.
#[derive(Debug, Clone)]
pub struct TaskbarLayout {
    pub bar: Rect,
    pub start_orb_rect: Rect,
    pub start_orb_center: (i32, i32),
    pub items: Vec<TaskbarItem>,
    pub update_rect: Rect,
    pub net_rect: Rect,
    pub lang_rect: Rect,
    pub clock_rect: Rect,
    pub show_desktop_rect: Rect,
}

/// Action returned when clicking an interactive control on the Taskbar or Aero Peek card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarAction {
    None,
    ToggleStartMenu,
    ClickApp {
        app: DesktopAppId,
        primary_win: Option<WindowId>,
    },
    PeekFocusWindow(WindowId),
    PeekCloseWindow(WindowId),
    OpenAutoUpdate,
    ToggleLanguage,
    ToggleIme,
    ToggleCalendar,
    ToggleShowDesktop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TaskbarHover {
    #[default]
    None,
    StartOrb,
    AppItem(usize),
    UpdateBadge,
    Network,
    LangPill,
    Clock,
    ShowDesktop,
}

/// Stateful Windows 7 40px Glossy Aero Glass Taskbar + Aero Peek hover controller.
#[derive(Debug, Clone)]
pub struct Taskbar {
    hover: TaskbarHover,
    peek: Option<AeroPeekState>,
}

impl Default for Taskbar {
    fn default() -> Self {
        Self::new()
    }
}

impl Taskbar {
    pub fn new() -> Self {
        Self {
            hover: TaskbarHover::None,
            peek: None,
        }
    }

    /// Returns the currently visible Aero Peek hover preview card, if any.
    pub fn active_peek(&self) -> Option<&AeroPeekState> {
        self.peek.as_ref()
    }

    /// Dismisses any active Aero Peek hover preview.
    pub fn clear_peek(&mut self) {
        self.peek = None;
    }

    /// Clears hover highlight states (e.g. when pointer moves off the taskbar).
    pub fn clear_hover(&mut self) {
        self.hover = TaskbarHover::None;
    }

    /// Computes complete taskbar geometry for `(screen_w, screen_h)` and current open windows.
    pub fn layout(
        &self,
        screen_w: u32,
        screen_h: u32,
        windows: &[Window],
        window_apps: &[(WindowId, DesktopAppId)],
        focused_id: Option<WindowId>,
        lang: Language,
    ) -> TaskbarLayout {
        let bar_y = screen_h.saturating_sub(TASKBAR_HEIGHT) as i32;
        let bar = Rect::new(0, bar_y, screen_w, TASKBAR_HEIGHT);

        let start_orb_rect = Rect::new(4, bar_y, 46, TASKBAR_HEIGHT);
        let start_orb_center = (27, bar_y + (TASKBAR_HEIGHT as i32) / 2);

        // Right System Tray (laid out right-to-left)
        let show_desktop_w = 12u32;
        let show_desktop_rect = Rect::new(
            (screen_w as i32 - show_desktop_w as i32).max(0),
            bar_y,
            show_desktop_w,
            TASKBAR_HEIGHT,
        );

        let clock_w = 88u32;
        let clock_rect = Rect::new(
            (show_desktop_rect.x - clock_w as i32 - 2).max(0),
            bar_y + 2,
            clock_w,
            TASKBAR_HEIGHT - 4,
        );

        let lang_w = 36u32;
        let lang_rect = Rect::new(
            (clock_rect.x - lang_w as i32 - 4).max(0),
            bar_y + 8,
            lang_w,
            24,
        );

        let net_w = 26u32;
        let net_rect = Rect::new(
            (lang_rect.x - net_w as i32 - 4).max(0),
            bar_y + 6,
            net_w,
            28,
        );

        let update_w = 28u32;
        let update_rect = Rect::new(
            (net_rect.x - update_w as i32 - 2).max(0),
            bar_y + 6,
            update_w,
            28,
        );

        // Build ordered app slots: pinned Quick Launch apps first, then any additional running apps.
        let mut ordered_apps: Vec<(DesktopAppId, bool)> = Vec::new();
        for &app in &DesktopAppId::PINNED_TASKBAR {
            ordered_apps.push((app, true));
        }
        for &(_, app) in window_apps {
            if !ordered_apps.iter().any(|&(a, _)| a == app) {
                ordered_apps.push((app, false));
            }
        }

        let pills_left = start_orb_rect.right() + 10;
        let pills_right = (update_rect.x - 10).max(pills_left);
        let avail_w = (pills_right - pills_left) as u32;
        let count = ordered_apps.len().max(1) as u32;
        let gap = 5u32;
        let max_pill_w = 128u32;
        let pill_w = if avail_w > count * gap {
            ((avail_w - (count.saturating_sub(1)) * gap) / count).clamp(44, max_pill_w)
        } else {
            44
        };

        let mut items = Vec::with_capacity(ordered_apps.len());
        let mut cursor_x = pills_left;

        for (app, is_pinned) in ordered_apps {
            let mut app_wins: Vec<WindowId> = Vec::new();
            for &(wid, a) in window_apps {
                if a == app && windows.iter().any(|w| w.id == wid) {
                    app_wins.push(wid);
                }
            }

            // Pick topmost window of this app for title & focus status
            let top_win = windows
                .iter()
                .rev()
                .find(|w| app_wins.contains(&w.id));

            let is_focused = top_win.is_some_and(|w| focused_id == Some(w.id) && w.is_visible_on_desktop());
            let is_minimized = !app_wins.is_empty()
                && app_wins.iter().all(|&wid| {
                    windows
                        .iter()
                        .find(|w| w.id == wid)
                        .is_none_or(|w| w.state == WindowState::Minimized)
                });
            let title = top_win
                .map(|w| w.title.clone())
                .unwrap_or_else(|| app.name(lang).to_string());

            let rect = Rect::new(cursor_x, bar_y + 3, pill_w, TASKBAR_HEIGHT - 6);
            if rect.right() <= pills_right + 2 {
                items.push(TaskbarItem {
                    app,
                    windows: app_wins,
                    title,
                    is_focused,
                    is_minimized,
                    is_pinned,
                    rect,
                });
            }
            cursor_x += (pill_w + gap) as i32;
        }

        TaskbarLayout {
            bar,
            start_orb_rect,
            start_orb_center,
            items,
            update_rect,
            net_rect,
            lang_rect,
            clock_rect,
            show_desktop_rect,
        }
    }

    /// Updates hover states and Aero Peek popup card for cursor `(x, y)`.
    /// Returns `true` if cursor is currently over the taskbar or active Aero Peek card.
    #[allow(clippy::too_many_arguments)]
    pub fn on_mouse_move(
        &mut self,
        x: i32,
        y: i32,
        screen_w: u32,
        screen_h: u32,
        windows: &[Window],
        window_apps: &[(WindowId, DesktopAppId)],
        focused_id: Option<WindowId>,
        lang: Language,
        suppress_peek: bool,
    ) -> bool {
        let lay = self.layout(screen_w, screen_h, windows, window_apps, focused_id, lang);

        // Keep Aero Peek open when hovering directly over the preview card itself
        if !suppress_peek {
            if let Some(ref mut peek) = self.peek {
                // Verify peeked window still exists
                let still_open = windows.iter().any(|w| w.id == peek.win_id);
                if !still_open {
                    self.peek = None;
                } else if peek.card_rect.contains(x, y) {
                    peek.close_hovered = peek.close_rect.contains(x, y);
                    self.hover = TaskbarHover::None;
                    return true;
                }
            }
        } else {
            self.peek = None;
        }

        if !lay.bar.contains(x, y) {
            self.hover = TaskbarHover::None;
            // Allow tiny vertical bridge (6px) between taskbar button and peek card so cursor
            // moving straight up into the Aero Peek card never drops the preview!
            if let Some(ref peek) = self.peek {
                let bridge = Rect::new(
                    peek.card_rect.x,
                    peek.card_rect.bottom(),
                    peek.card_rect.w,
                    12,
                );
                if bridge.contains(x, y) {
                    return true;
                }
            }
            self.peek = None;
            return false;
        }

        if lay.start_orb_rect.contains(x, y) {
            self.hover = TaskbarHover::StartOrb;
            self.peek = None;
        } else if lay.show_desktop_rect.contains(x, y) {
            self.hover = TaskbarHover::ShowDesktop;
            self.peek = None;
        } else if lay.clock_rect.contains(x, y) {
            self.hover = TaskbarHover::Clock;
            self.peek = None;
        } else if lay.lang_rect.contains(x, y) {
            self.hover = TaskbarHover::LangPill;
            self.peek = None;
        } else if lay.net_rect.contains(x, y) {
            self.hover = TaskbarHover::Network;
            self.peek = None;
        } else if lay.update_rect.contains(x, y) {
            self.hover = TaskbarHover::UpdateBadge;
            self.peek = None;
        } else if let Some((idx, item)) = lay
            .items
            .iter()
            .enumerate()
            .find(|(_, it)| it.rect.contains(x, y))
        {
            self.hover = TaskbarHover::AppItem(idx);
            if !suppress_peek {
                if let Some(&win_id) = item.windows.last() {
                    self.peek = Some(build_peek_state(
                        item.app,
                        win_id,
                        &item.title,
                        item.rect,
                        screen_w,
                        lay.bar.y,
                    ));
                } else {
                    self.peek = None;
                }
            }
        } else {
            self.hover = TaskbarHover::None;
            self.peek = None;
        }

        true
    }

    /// Handles a mouse click `(x, y)` on the Taskbar or active Aero Peek card.
    #[allow(clippy::too_many_arguments)]
    pub fn on_click(
        &mut self,
        x: i32,
        y: i32,
        right_button: bool,
        screen_w: u32,
        screen_h: u32,
        windows: &[Window],
        window_apps: &[(WindowId, DesktopAppId)],
        focused_id: Option<WindowId>,
        lang: Language,
    ) -> Option<TaskbarAction> {
        // 1. Check Aero Peek hover preview card click first
        if let Some(peek) = self.peek.clone() {
            if peek.card_rect.contains(x, y) {
                self.peek = None;
                if peek.close_rect.contains(x, y) && !right_button {
                    return Some(TaskbarAction::PeekCloseWindow(peek.win_id));
                }
                if !right_button {
                    return Some(TaskbarAction::PeekFocusWindow(peek.win_id));
                }
                return Some(TaskbarAction::None);
            }
        }

        let lay = self.layout(screen_w, screen_h, windows, window_apps, focused_id, lang);
        if !lay.bar.contains(x, y) {
            return None;
        }

        if lay.start_orb_rect.contains(x, y) {
            self.peek = None;
            return Some(TaskbarAction::ToggleStartMenu);
        }
        if lay.show_desktop_rect.contains(x, y) {
            self.peek = None;
            return Some(TaskbarAction::ToggleShowDesktop);
        }
        if lay.clock_rect.contains(x, y) {
            self.peek = None;
            return Some(TaskbarAction::ToggleCalendar);
        }
        if lay.lang_rect.contains(x, y) {
            self.peek = None;
            return Some(if right_button {
                TaskbarAction::ToggleIme
            } else {
                TaskbarAction::ToggleLanguage
            });
        }
        if lay.update_rect.contains(x, y) {
            self.peek = None;
            return Some(TaskbarAction::OpenAutoUpdate);
        }
        if lay.net_rect.contains(x, y) {
            return Some(TaskbarAction::None);
        }

        for item in &lay.items {
            if item.rect.contains(x, y) {
                self.peek = None;
                return Some(TaskbarAction::ClickApp {
                    app: item.app,
                    primary_win: item.windows.last().copied(),
                });
            }
        }

        Some(TaskbarAction::None)
    }

    /// Renders the 40px Glossy Aero Glass Taskbar, Start Orb, app pills, and System Tray.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        canvas: &mut Canvas<'_>,
        font: &FontRenderer<'_>,
        status: &DesktopStatusInfo,
        theme: AeroThemeColor,
        blur_radius: u32,
        opacity: u8,
        windows: &[Window],
        window_apps: &[(WindowId, DesktopAppId)],
        focused_id: Option<WindowId>,
        start_menu_open: bool,
        calendar_open: bool,
        show_desktop_active: bool,
        tick: u64,
    ) {
        let w = canvas.width();
        let h = canvas.height();
        if w == 0 || h < TASKBAR_HEIGHT {
            return;
        }
        let palette = AeroPalette::from_theme(theme);
        let lay = self.layout(w, h, windows, window_apps, focused_id, status.language);

        // 1. Real frosted Aero Glass 40px taskbar surface
        let bar_opts = AeroGlassOptions {
            theme,
            blur_radius,
            opacity: opacity.max(180),
            r_tl: 0,
            r_tr: 0,
            r_br: 0,
            r_bl: 0,
            focused: true,
            draw_shadow: false,
            draw_reflections: true,
            draw_borders: false,
            custom_tint: Some(palette.taskbar_tint),
        };
        draw_aero_glass_panel_ex(canvas, lay.bar, bar_opts);

        // Signature Windows 7 glossy top rim: 1px dark outer hairline + 1px radiant white highlight
        canvas.fill_rect_alpha(Rect::new(0, lay.bar.y, w, 1), 0xCC06_101C);
        canvas.fill_rect_alpha(Rect::new(0, lay.bar.y + 1, w, 1), 0x7EFF_FFFF);
        // Subtle glossy upper half sheen
        canvas.fill_gradient_v(
            Rect::new(0, lay.bar.y + 2, w, 14),
            0x28FF_FFFF,
            0x02FF_FFFF,
        );

        // 2. Iconic glowing round Astralis Start Orb
        draw_aero_start_orb(
            canvas,
            lay.start_orb_center.0,
            lay.start_orb_center.1,
            18,
            self.hover == TaskbarHover::StartOrb,
            start_menu_open,
            theme,
        );

        // 3. Pinned Quick Launch & Running App Glass Pills
        for (idx, item) in lay.items.iter().enumerate() {
            let hovered = self.hover == TaskbarHover::AppItem(idx);
            draw_taskbar_pill(canvas, item, hovered, theme, font);
        }

        // Subtle etched separator before System Tray
        draw_aero_separator(canvas, lay.update_rect.x - 6, lay.bar.y + 7, 26, true);

        // 4. System Tray: Auto-Update Shield Badge
        if self.hover == TaskbarHover::UpdateBadge {
            canvas.fill_rounded_rect(lay.update_rect, 4, 0x3CFF_FFFF);
            canvas.stroke_rounded_rect(lay.update_rect, 4, 0x60FF_FFFF);
        }
        draw_update_shield_icon(
            canvas,
            lay.update_rect,
            status.update_available.is_some(),
            tick,
        );

        // 5. System Tray: Network status icon
        if self.hover == TaskbarHover::Network {
            canvas.fill_rounded_rect(lay.net_rect, 4, 0x3CFF_FFFF);
            canvas.stroke_rounded_rect(lay.net_rect, 4, 0x60FF_FFFF);
        }
        draw_network_icon(canvas, lay.net_rect, status.net_connected);

        // 6. System Tray: Clickable `한`/`EN` Language & IME pill
        let lang_bg = if self.hover == TaskbarHover::LangPill {
            lighten(palette.accent, 30)
        } else if status.language == Language::Korean {
            with_alpha(palette.accent, 0xD8)
        } else {
            0xC82C_5278
        };
        draw_aero_badge(
            canvas,
            lay.lang_rect,
            status.language.short_label(),
            lang_bg,
            0xFFFF_FFFF,
            font,
        );
        // Tiny emerald dot at corner when Korean 2-Beolsik IME is active
        if status.ime_hangul {
            canvas.draw_circle_aa(
                lay.lang_rect.right() - 4,
                lay.lang_rect.y + 4,
                2,
                0xFF42_FF8E,
            );
        }

        // 7. System Tray: Live Clock & Date (`HH:MM` / `YYYY-MM-DD`)
        if self.hover == TaskbarHover::Clock || calendar_open {
            canvas.fill_rounded_gradient_v(lay.clock_rect, 4, 0x52FF_FFFF, 0x24A0_D8FF);
            canvas.stroke_rounded_rect(lay.clock_rect, 4, 0x70FF_FFFF);
        }
        let clock_str = status.time.format_clock();
        let date_str = format!(
            "{:04}-{:02}-{:02}",
            status.time.year, status.time.month, status.time.day
        );
        let (cw, _) = font.measure_str(13, &clock_str);
        let (dw, _) = font.measure_str(11, &date_str);
        let cx = lay.clock_rect.x + (lay.clock_rect.w as i32 - cw as i32) / 2;
        let dx = lay.clock_rect.x + (lay.clock_rect.w as i32 - dw as i32) / 2;
        canvas.draw_text_clipped(
            font,
            13,
            lay.clock_rect,
            cx,
            lay.clock_rect.y + 3,
            &clock_str,
            0xFFFF_FFFF,
        );
        canvas.draw_text_clipped(
            font,
            11,
            lay.clock_rect,
            dx,
            lay.clock_rect.y + 19,
            &date_str,
            0xE0DE_EEFF,
        );

        // 8. Far-right 12px Windows 7 Show Desktop vertical glass peek strip
        let sd = lay.show_desktop_rect;
        let (sd_top, sd_bot) = if self.hover == TaskbarHover::ShowDesktop || show_desktop_active {
            (0x88CF_EEFF, 0x705C_B2F0)
        } else {
            (0x40FF_FFFF, 0x2688_A8C8)
        };
        canvas.fill_gradient_v(sd, sd_top, sd_bot);
        canvas.fill_rect_alpha(Rect::new(sd.x, sd.y, 1, sd.h), 0xB808_1424);
        canvas.fill_rect_alpha(Rect::new(sd.x + 1, sd.y + 1, 1, sd.h.saturating_sub(1)), 0x80FF_FFFF);

        // 9. Optional subtle Network tooltip when hovering the network tray icon
        if self.hover == TaskbarHover::Network {
            let tip = if status.net_connected {
                format!(
                    "{} ({})",
                    tr(status.language, TextKey::TaskbarNetworkConnected),
                    status.format_ip()
                )
            } else {
                tr(status.language, TextKey::TaskbarNetworkOffline).to_string()
            };
            draw_tray_tooltip(canvas, lay.net_rect, &tip, theme, font);
        } else if self.hover == TaskbarHover::UpdateBadge {
            let tip = if let Some(ref ver) = status.update_available {
                match status.language {
                    Language::Korean => format!("업데이트 가능: v{ver}"),
                    Language::English => format!("Update available: v{ver}"),
                }
            } else {
                tr(status.language, TextKey::UpdateStatusUpToDate).to_string()
            };
            draw_tray_tooltip(canvas, lay.update_rect, &tip, theme, font);
        }
    }

    /// Renders the frosted-glass Aero Peek hover preview card above the hovered open taskbar button.
    pub fn render_peek(
        &self,
        canvas: &mut Canvas<'_>,
        font: &FontRenderer<'_>,
        theme: AeroThemeColor,
        blur_radius: u32,
        opacity: u8,
    ) {
        let Some(ref peek) = self.peek else {
            return;
        };
        let palette = AeroPalette::from_theme(theme);

        // Frosted Aero Glass outer preview card
        let opts = AeroGlassOptions {
            theme,
            blur_radius: blur_radius.min(6),
            opacity: opacity.max(175),
            r_tl: 8,
            r_tr: 8,
            r_br: 8,
            r_bl: 8,
            focused: true,
            draw_shadow: true,
            draw_reflections: true,
            draw_borders: true,
            custom_tint: Some(palette.taskbar_tint),
        };
        draw_aero_glass_panel_ex(canvas, peek.card_rect, opts);

        // Header row: 16x16 app icon + window title + mini red close `✕` button
        let icon_rect = Rect::new(peek.card_rect.x + 8, peek.card_rect.y + 7, 16, 16);
        draw_app_icon(canvas, peek.app, icon_rect);

        let title_clip = Rect::from_ltrb(
            icon_rect.right() + 6,
            peek.card_rect.y + 5,
            peek.close_rect.x - 4,
            peek.card_rect.y + 25,
        );
        canvas.draw_text_clipped(
            font,
            12,
            title_clip,
            icon_rect.right() + 6,
            peek.card_rect.y + 8,
            &peek.title,
            0xFFFF_FFFF,
        );

        // Mini ruby-red close `✕` button
        let (ct0, ct1) = if peek.close_hovered {
            (0xF8FF_8A7E, 0xF8D8_1C14)
        } else {
            (0xDCE4_766E, 0xDCAD_261E)
        };
        canvas.fill_rounded_gradient_v(peek.close_rect, 3, ct0, ct1);
        canvas.stroke_rounded_rect(peek.close_rect, 3, 0xB8FF_C4BE);
        draw_mini_close_x(canvas, peek.close_rect, 0xFFFF_FFFF);

        // Miniature stylized Aero window wireframe preview inside card
        draw_mini_window_preview(canvas, peek.preview_rect, peek.app, theme);
    }
}

fn build_peek_state(
    app: DesktopAppId,
    win_id: WindowId,
    title: &str,
    btn_rect: Rect,
    screen_w: u32,
    bar_y: i32,
) -> AeroPeekState {
    let card_w = 204u32;
    let card_h = 136u32;
    let ideal_x = btn_rect.x + (btn_rect.w as i32 - card_w as i32) / 2;
    let max_x = (screen_w as i32 - card_w as i32 - 8).max(8);
    let card_x = ideal_x.clamp(8, max_x);
    let card_y = (bar_y - card_h as i32 - 6).max(8);
    let card_rect = Rect::new(card_x, card_y, card_w, card_h);
    let close_rect = Rect::new(card_rect.right() - 26, card_rect.y + 6, 19, 17);
    let preview_rect = Rect::new(
        card_rect.x + 10,
        card_rect.y + 28,
        card_rect.w.saturating_sub(20),
        card_rect.h.saturating_sub(38),
    );
    AeroPeekState {
        app,
        win_id,
        title: title.to_string(),
        card_rect,
        preview_rect,
        close_rect,
        close_hovered: false,
    }
}

fn draw_taskbar_pill(
    canvas: &mut Canvas<'_>,
    item: &TaskbarItem,
    hovered: bool,
    theme: AeroThemeColor,
    font: &FontRenderer<'_>,
) {
    let rect = item.rect;
    if rect.is_empty() {
        return;
    }
    let palette = AeroPalette::from_theme(theme);
    let is_open = !item.windows.is_empty();
    let r = 4u32;

    if item.is_focused {
        // Radiant focused Windows 7 glass pill
        let top = Rect::new(rect.x, rect.y, rect.w, rect.h / 2);
        let bot = Rect::new(rect.x, rect.y + (rect.h / 2) as i32, rect.w, rect.h - rect.h / 2);
        canvas.fill_rounded_gradient_v_corners(
            top,
            r,
            r,
            0,
            0,
            0x96FF_FFFF,
            with_alpha(palette.accent_light, 0x70),
        );
        canvas.fill_rounded_gradient_v_corners(
            bot,
            0,
            0,
            r,
            r,
            with_alpha(palette.accent, 0x72),
            with_alpha(palette.accent_light, 0x90),
        );
        let inner = rect.inset(1, 1);
        if !inner.is_empty() {
            canvas.stroke_rounded_rect(inner, r.saturating_sub(1), 0xB8FF_FFFF);
        }
        canvas.stroke_rounded_rect(rect, r, 0xCC10_2438);
    } else if is_open || hovered {
        let (t0, t1, b0, b1) = if hovered {
            (
                0x74FF_FFFF,
                with_alpha(palette.accent_light, 0x58),
                with_alpha(palette.accent, 0x54),
                with_alpha(palette.accent_light, 0x78),
            )
        } else {
            (0x44FF_FFFF, 0x26C8_E4FA, 0x2080_A8CC, 0x34A8_D4F6)
        };
        let top = Rect::new(rect.x, rect.y, rect.w, rect.h / 2);
        let bot = Rect::new(rect.x, rect.y + (rect.h / 2) as i32, rect.w, rect.h - rect.h / 2);
        canvas.fill_rounded_gradient_v_corners(top, r, r, 0, 0, t0, t1);
        canvas.fill_rounded_gradient_v_corners(bot, 0, 0, r, r, b0, b1);
        let inner = rect.inset(1, 1);
        if !inner.is_empty() {
            canvas.stroke_rounded_rect(inner, r.saturating_sub(1), 0x68FF_FFFF);
        }
        canvas.stroke_rounded_rect(rect, r, 0x9810_2030);
    }

    // Stacked right edge peek when multiple windows of the same app are open
    if item.windows.len() > 1 {
        canvas.fill_rect_alpha(
            Rect::new(rect.right() - 3, rect.y + 3, 2, rect.h.saturating_sub(6)),
            0x90FF_FFFF,
        );
    }

    // Subtle luminous underline bar for running windows
    if is_open {
        let bar_col = if item.is_focused {
            lighten(palette.accent, 110)
        } else if item.is_minimized {
            0x90A8_C8E4
        } else {
            with_alpha(palette.accent_light, 0xD8)
        };
        let bar_h = if item.is_focused { 3 } else { 2 };
        canvas.fill_rounded_rect(
            Rect::new(
                rect.x + 5,
                rect.bottom() - bar_h as i32,
                rect.w.saturating_sub(10),
                bar_h,
            ),
            1,
            bar_col,
        );
    }

    // App icon (centered if narrow pill, left-aligned with title if spacious pill)
    let icon_sz = 22u32;
    if rect.w < 68 {
        let icon_rect = Rect::new(
            rect.x + (rect.w as i32 - icon_sz as i32) / 2,
            rect.y + (rect.h as i32 - icon_sz as i32) / 2,
            icon_sz,
            icon_sz,
        );
        draw_app_icon(canvas, item.app, icon_rect);
    } else {
        let icon_rect = Rect::new(
            rect.x + 7,
            rect.y + (rect.h as i32 - icon_sz as i32) / 2,
            icon_sz,
            icon_sz,
        );
        draw_app_icon(canvas, item.app, icon_rect);

        let tx = icon_rect.right() + 6;
        let clip = Rect::from_ltrb(tx, rect.y + 2, rect.right() - 6, rect.bottom() - 3);
        let (_, th) = font.measure_str(12, &item.title);
        let ty = rect.y + (rect.h as i32 - th as i32) / 2;
        canvas.draw_text_clipped(
            font,
            12,
            clip,
            tx,
            ty,
            &item.title,
            if item.is_focused || hovered { 0xFFFF_FFFF } else { 0xE8EC_F6FF },
        );
    }
}

fn draw_mini_window_preview(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    app: DesktopAppId,
    theme: AeroThemeColor,
) {
    if rect.w < 20 || rect.h < 20 {
        return;
    }
    let palette = AeroPalette::from_theme(theme);
    // Miniature glass window frame
    canvas.fill_rounded_rect(rect, 4, 0xFFEA_F0F8);
    let tb = Rect::new(rect.x, rect.y, rect.w, 14);
    canvas.fill_rounded_gradient_v_corners(
        tb,
        4,
        4,
        0,
        0,
        lighten(palette.accent, 60),
        palette.accent,
    );
    // Mini caption dots
    canvas.fill_rect(Rect::new(tb.right() - 14, tb.y + 4, 10, 5), 0xFFE0_483E);
    canvas.fill_rect(Rect::new(tb.right() - 24, tb.y + 4, 8, 5), 0xB8FF_FFFF);

    let client = Rect::new(
        rect.x + 2,
        tb.bottom(),
        rect.w.saturating_sub(4),
        rect.h.saturating_sub(16),
    );
    if client.is_empty() {
        return;
    }
    match app {
        DesktopAppId::Terminal => {
            canvas.fill_rect(client, 0xFF0E_1824);
            canvas.fill_rect(Rect::new(client.x + 6, client.y + 8, 48, 3), 0xFF3E_F098);
            canvas.fill_rect(Rect::new(client.x + 6, client.y + 16, 84, 3), 0xFF98_D4F8);
            canvas.fill_rect(Rect::new(client.x + 6, client.y + 24, 64, 3), 0xFF70_C0E8);
            canvas.fill_rect(Rect::new(client.x + 6, client.y + 34, 24, 3), 0xFF3E_F098);
        }
        DesktopAppId::TaskManager => {
            canvas.fill_rect(client, 0xFFF4_F8FC);
            let graph = client.inset(8, 8);
            canvas.fill_rect(graph, 0xFF08_2212);
            let y_base = graph.bottom() - 8;
            canvas.draw_line(graph.x + 4, y_base - 8, graph.x + 28, y_base - 24, 0xFF3C_FF78);
            canvas.draw_line(graph.x + 28, y_base - 24, graph.x + 56, y_base - 14, 0xFF3C_FF78);
            canvas.draw_line(graph.x + 56, y_base - 14, graph.x + 92, y_base - 32, 0xFF3C_FF78);
            canvas.draw_line(graph.x + 92, y_base - 32, graph.right() - 6, y_base - 18, 0xFF3C_FF78);
        }
        DesktopAppId::Explorer => {
            canvas.fill_rect(client, 0xFFFF_FFFF);
            let side = Rect::new(client.x, client.y, client.w / 3, client.h);
            canvas.fill_rect(side, 0xFFEB_F3FC);
            for i in 0..4i32 {
                canvas.fill_rect(
                    Rect::new(side.right() + 8, client.y + 8 + i * 14, 10, 8),
                    0xFFE8_AC2C,
                );
                canvas.fill_rect(
                    Rect::new(side.right() + 24, client.y + 10 + i * 14, 58, 4),
                    0xFF94_A8BC,
                );
            }
        }
        DesktopAppId::Calculator => {
            canvas.fill_rect(client, 0xFFE6_EEF6);
            let lcd = Rect::new(client.x + 12, client.y + 6, client.w.saturating_sub(24), 14);
            canvas.fill_rect(lcd, 0xFFD4_F0E4);
            for row in 0..3i32 {
                for col in 0..4i32 {
                    canvas.fill_rect(
                        Rect::new(client.x + 14 + col * 36, client.y + 26 + row * 14, 28, 10),
                        0xFFFF_FFFF,
                    );
                }
            }
        }
        DesktopAppId::AutoUpdate => {
            canvas.fill_rect(client, 0xFFF4_F8FC);
            canvas.fill_rect(
                Rect::new(client.x + 8, client.y + 8, client.w.saturating_sub(16), 18),
                0xFF22_9C58,
            );
            canvas.fill_rect(
                Rect::new(client.x + 8, client.y + 34, client.w.saturating_sub(36), 8),
                0xFF33_99FF,
            );
        }
        _ => {
            canvas.fill_rect(client, 0xFFFF_FFFF);
            for i in 0..4i32 {
                canvas.fill_rect(
                    Rect::new(
                        client.x + 10,
                        client.y + 10 + i * 13,
                        client.w.saturating_sub(24 + (i as u32 % 2) * 28),
                        4,
                    ),
                    0xFFA6_B8CC,
                );
            }
        }
    }
    canvas.stroke_rounded_rect(rect, 4, darken(palette.accent, 40));
}

fn draw_tray_tooltip(
    canvas: &mut Canvas<'_>,
    anchor: Rect,
    text: &str,
    theme: AeroThemeColor,
    font: &FontRenderer<'_>,
) {
    let (tw, th) = font.measure_str(12, text);
    let box_w = tw + 18;
    let box_h = th + 10;
    let max_x = (canvas.width() as i32 - box_w as i32 - 6).max(4);
    let bx = (anchor.x + (anchor.w as i32 - box_w as i32) / 2).clamp(4, max_x);
    let by = (anchor.y - box_h as i32 - 8).max(4);
    let rect = Rect::new(bx, by, box_w, box_h);
    let palette = AeroPalette::from_theme(theme);
    canvas.fill_rounded_rect(rect, 5, with_alpha(palette.taskbar_tint, 0xEC));
    canvas.stroke_rounded_rect(rect, 5, 0xA8FF_FFFF);
    canvas.draw_text_clipped(font, 12, rect.inset(6, 2), rect.x + 9, rect.y + 5, text, 0xFFFF_FFFF);
}

// ============================================================================
// Frosted-Glass Aero Calendar Popup
// ============================================================================

/// Computed screen-space geometry for [`CalendarPopup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarLayout {
    pub bounds: Rect,
    pub prev_month_btn: Rect,
    pub month_header: Rect,
    pub next_month_btn: Rect,
    pub grid_rect: Rect,
}

/// Interactive frosted-glass Windows 7 Aero Calendar Popup anchored above the tray clock.
#[derive(Debug, Clone)]
pub struct CalendarPopup {
    open: bool,
    view_year: u16,
    view_month: u8,
    hover_prev: bool,
    hover_next: bool,
}

impl Default for CalendarPopup {
    fn default() -> Self {
        Self::new()
    }
}

impl CalendarPopup {
    pub fn new() -> Self {
        Self {
            open: false,
            view_year: 2026,
            view_month: 1,
            hover_prev: false,
            hover_next: false,
        }
    }

    #[inline]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the calendar synced to `today`'s year & month.
    pub fn open(&mut self, today: SystemTime) {
        self.open = true;
        self.view_year = today.year.max(1970);
        self.view_month = today.month.clamp(1, 12);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hover_prev = false;
        self.hover_next = false;
    }

    pub fn toggle(&mut self, today: SystemTime) {
        if self.open {
            self.close();
        } else {
            self.open(today);
        }
    }

    pub fn prev_month(&mut self) {
        if self.view_month <= 1 {
            self.view_month = 12;
            self.view_year = self.view_year.saturating_sub(1).max(1970);
        } else {
            self.view_month -= 1;
        }
    }

    pub fn next_month(&mut self) {
        if self.view_month >= 12 {
            self.view_month = 1;
            self.view_year = self.view_year.saturating_add(1).min(9999);
        } else {
            self.view_month += 1;
        }
    }

    #[inline]
    pub const fn view_year_month(&self) -> (u16, u8) {
        (self.view_year, self.view_month)
    }

    pub fn layout(&self, screen_w: u32, screen_h: u32, taskbar_h: u32) -> CalendarLayout {
        let w = 272u32.min(screen_w.saturating_sub(12)).max(220);
        let h = 276u32.min(screen_h.saturating_sub(taskbar_h + 12)).max(220);
        let x = (screen_w as i32 - w as i32 - 8).max(4);
        let y = (screen_h as i32 - taskbar_h as i32 - h as i32 - 6).max(4);
        let bounds = Rect::new(x, y, w, h);

        let nav_y = bounds.y + 62;
        let prev_month_btn = Rect::new(bounds.x + 14, nav_y, 26, 22);
        let next_month_btn = Rect::new(bounds.right() - 40, nav_y, 26, 22);
        let month_header = Rect::from_ltrb(
            prev_month_btn.right() + 4,
            nav_y,
            next_month_btn.x - 4,
            nav_y + 22,
        );
        let grid_rect = Rect::new(
            bounds.x + 14,
            nav_y + 28,
            bounds.w.saturating_sub(28),
            bounds.h.saturating_sub(116),
        );

        CalendarLayout {
            bounds,
            prev_month_btn,
            month_header,
            next_month_btn,
            grid_rect,
        }
    }

    /// Updates hover state for `(x, y)`. Returns `true` if inside the Calendar popup.
    pub fn on_mouse_move(
        &mut self,
        x: i32,
        y: i32,
        screen_w: u32,
        screen_h: u32,
        taskbar_h: u32,
    ) -> bool {
        if !self.open {
            return false;
        }
        let lay = self.layout(screen_w, screen_h, taskbar_h);
        if !lay.bounds.contains(x, y) {
            self.hover_prev = false;
            self.hover_next = false;
            return false;
        }
        self.hover_prev = lay.prev_month_btn.contains(x, y);
        self.hover_next = lay.next_month_btn.contains(x, y);
        true
    }

    /// Handles a click inside the Calendar popup. Returns `true` if inside bounds.
    pub fn on_click(
        &mut self,
        x: i32,
        y: i32,
        screen_w: u32,
        screen_h: u32,
        taskbar_h: u32,
        today: SystemTime,
    ) -> bool {
        if !self.open {
            return false;
        }
        let lay = self.layout(screen_w, screen_h, taskbar_h);
        if !lay.bounds.contains(x, y) {
            return false;
        }
        if lay.prev_month_btn.contains(x, y) {
            self.prev_month();
        } else if lay.next_month_btn.contains(x, y) {
            self.next_month();
        } else if lay.month_header.contains(x, y) {
            self.view_year = today.year.max(1970);
            self.view_month = today.month.clamp(1, 12);
        }
        true
    }

    /// Renders the frosted-glass Windows 7 Aero Calendar Popup with full month grid and today highlight.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        canvas: &mut Canvas<'_>,
        font: &FontRenderer<'_>,
        status: &DesktopStatusInfo,
        theme: AeroThemeColor,
        blur_radius: u32,
        opacity: u8,
        taskbar_h: u32,
    ) {
        if !self.open {
            return;
        }
        let w = canvas.width();
        let h = canvas.height();
        let palette = AeroPalette::from_theme(theme);
        let lay = self.layout(w, h, taskbar_h);
        let lang = status.language;
        let today = status.time;

        // 1. Frosted Aero Glass outer shell
        let opts = AeroGlassOptions {
            theme,
            blur_radius: blur_radius.min(7),
            opacity: opacity.max(185),
            r_tl: 9,
            r_tr: 9,
            r_br: 9,
            r_bl: 9,
            focused: true,
            draw_shadow: true,
            draw_reflections: true,
            draw_borders: true,
            custom_tint: Some(palette.taskbar_tint),
        };
        draw_aero_glass_panel_ex(canvas, lay.bounds, opts);

        // 2. Live digital clock + full localized date header
        let live_time = format!(
            "{:02}:{:02}:{:02}",
            today.hour, today.minute, today.second
        );
        canvas.draw_text_glow(
            font,
            20,
            lay.bounds.x + 16,
            lay.bounds.y + 12,
            &live_time,
            0xFFFF_FFFF,
            0x5818_78D8,
        );
        let full_date = today.format_date(lang);
        canvas.draw_text(
            font,
            12,
            lay.bounds.x + 16,
            lay.bounds.y + 38,
            &full_date,
            0xDCE0_F2FF,
        );

        // 3. Crisp frosted white inner calendar card
        let inner_card = Rect::new(
            lay.bounds.x + 10,
            lay.bounds.y + 56,
            lay.bounds.w.saturating_sub(20),
            lay.bounds.h.saturating_sub(84),
        );
        canvas.fill_rounded_gradient_v(inner_card, 6, 0xFAFF_FFFF, 0xF2EE_F4FA);
        canvas.stroke_rounded_rect(inner_card, 6, 0xC090_A8C2);

        // Month navigation bar
        draw_nav_arrow_btn(canvas, lay.prev_month_btn, "<", self.hover_prev, font);
        draw_nav_arrow_btn(canvas, lay.next_month_btn, ">", self.hover_next, font);
        let month_label = format_month_header(self.view_year, self.view_month, lang);
        let (mw, mh) = font.measure_str(13, &month_label);
        let mx = lay.month_header.x + (lay.month_header.w as i32 - mw as i32) / 2;
        let my = lay.month_header.y + (lay.month_header.h as i32 - mh as i32) / 2;
        canvas.draw_text_clipped(
            font,
            13,
            lay.month_header,
            mx,
            my,
            &month_label,
            0xFF0E_345E,
        );

        // 7-column weekday headers
        let weekdays: [&str; 7] = match lang {
            Language::Korean => ["일", "월", "화", "수", "목", "금", "토"],
            Language::English => ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"],
        };
        let col_w = (lay.grid_rect.w / 7).max(20);
        let row_h = ((lay.grid_rect.h.saturating_sub(20)) / 6).max(16);
        let grid_x0 = lay.grid_rect.x + ((lay.grid_rect.w - col_w * 7) / 2) as i32;
        let header_y = lay.grid_rect.y;

        for (col, &wd) in weekdays.iter().enumerate() {
            let cx = grid_x0 + (col as i32) * (col_w as i32);
            let col_color = if col == 0 {
                0xFFC8_3636
            } else if col == 6 {
                0xFF20_6EC4
            } else {
                0xFF48_5B70
            };
            let (ww, _) = font.measure_str(11, wd);
            let tx = cx + (col_w as i32 - ww as i32) / 2;
            canvas.draw_text(font, 11, tx, header_y + 2, wd, col_color);
        }
        canvas.fill_rect(
            Rect::new(grid_x0, header_y + 17, col_w * 7, 1),
            0xFFD0_DCE8,
        );

        // Full month calendar grid (up to 6 rows x 7 cols)
        let first_wd = weekday_of(self.view_year, self.view_month, 1) as usize;
        let total_days = days_in_month(self.view_year, self.view_month);
        let grid_y0 = header_y + 20;

        for day in 1..=total_days {
            let cell_idx = first_wd + (day as usize - 1);
            let row = cell_idx / 7;
            let col = cell_idx % 7;
            if row >= 6 {
                break;
            }
            let cell = Rect::new(
                grid_x0 + (col as i32) * (col_w as i32),
                grid_y0 + (row as i32) * (row_h as i32),
                col_w,
                row_h,
            );
            let is_today = self.view_year == today.year
                && self.view_month == today.month
                && day == today.day;

            if is_today {
                let hl = cell.inset(2, 1);
                canvas.fill_rounded_gradient_v(
                    hl,
                    4,
                    lighten(palette.accent, 65),
                    palette.accent,
                );
                canvas.stroke_rounded_rect(hl, 4, darken(palette.accent, 45));
            }

            let dstr = format!("{day}");
            let (dw, dh) = font.measure_str(12, &dstr);
            let tx = cell.x + (cell.w as i32 - dw as i32) / 2;
            let ty = cell.y + (cell.h as i32 - dh as i32) / 2;
            let txt_col = if is_today {
                0xFFFF_FFFF
            } else if col == 0 {
                0xFFC2_3636
            } else if col == 6 {
                0xFF1A_64B8
            } else {
                0xFF18_2434
            };
            canvas.draw_text_clipped(font, 12, cell, tx, ty, &dstr, txt_col);
        }

        // 4. Subtle system footer inside calendar glass frame
        let footer = format!(
            "{} • {}{}",
            status.firmware.as_str(),
            status.active_slot_label(),
            if status.is_live_mode { " • Live" } else { "" }
        );
        canvas.draw_text_clipped(
            font,
            11,
            Rect::new(lay.bounds.x + 12, lay.bounds.bottom() - 22, lay.bounds.w - 24, 16),
            lay.bounds.x + 14,
            lay.bounds.bottom() - 20,
            &footer,
            0xCCDA_ECFF,
        );
    }
}

fn draw_nav_arrow_btn(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    glyph: &str,
    hovered: bool,
    font: &FontRenderer<'_>,
) {
    if hovered {
        canvas.fill_rounded_gradient_v(rect, 3, 0xFFE6_F4FF, 0xFFC2_E2FC);
        canvas.stroke_rounded_rect(rect, 3, 0xFF64_A4DC);
    } else {
        canvas.fill_rounded_rect(rect, 3, 0xFFEA_EFF5);
        canvas.stroke_rounded_rect(rect, 3, 0xFFC0_CCD8);
    }
    let (tw, th) = font.measure_str(12, glyph);
    let tx = rect.x + (rect.w as i32 - tw as i32) / 2;
    let ty = rect.y + (rect.h as i32 - th as i32) / 2;
    canvas.draw_text(font, 12, tx, ty, glyph, 0xFF16_3A62);
}

fn format_month_header(year: u16, month: u8, lang: Language) -> String {
    match lang {
        Language::Korean => format!("{year}년 {month}월"),
        Language::English => {
            let mname = match month {
                1 => "January",
                2 => "February",
                3 => "March",
                4 => "April",
                5 => "May",
                6 => "June",
                7 => "July",
                8 => "August",
                9 => "September",
                10 => "October",
                11 => "November",
                12 => "December",
                _ => "Month",
            };
            format!("{mname} {year}")
        }
    }
}

/// Returns `true` if `year` is a Gregorian leap year.
pub const fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

/// Returns the number of calendar days in `(year, month)` (`1..=12`).
pub const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Pure-integer Sakamoto day-of-week (`0` = Sunday .. `6` = Saturday).
pub const fn weekday_of(year: u16, month: u8, day: u8) -> u8 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let m = if month < 1 {
        1
    } else if month > 12 {
        12
    } else {
        month
    } as i32;
    let d = if day < 1 {
        1
    } else if day > 31 {
        31
    } else {
        day
    } as i32;
    let mut y = year as i32;
    if m < 3 {
        y -= 1;
    }
    let rem = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d) % 7;
    (if rem < 0 { rem + 7 } else { rem }) as u8
}
