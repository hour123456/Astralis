//! Authentic Windows 7 Two-Column Aero Glass Start Menu (`StartMenu`) with live bilingual
//! Korean (`HangulIme`) & English search filtering, quick system links, and glossy power buttons.

use alloc::string::String;
use alloc::vec::Vec;
use aero_wm::{
    draw_aero_glass_panel_ex, draw_aero_separator, draw_aero_text_input, tr, AeroGlassOptions,
    AeroPalette, Canvas, HangulIme, ImeMode, Rect, TextKey,
};
use astralis_abi::{AeroThemeColor, KeyCode, Language, Modifiers};
use astralis_font::FontRenderer;

use crate::icons::{draw_app_icon, draw_power_icon, draw_search_magnifier, draw_user_avatar};
use crate::types::{DesktopAppId, DesktopEvent, DesktopStatusInfo};

/// Quick link entries shown in the right translucent dark-glass column of the Start Menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartQuickLink {
    Documents,
    Computer,
    ControlPanel,
    DeviceManager,
    AutoUpdate,
}

impl StartQuickLink {
    pub const ALL: [Self; 5] = [
        Self::Documents,
        Self::Computer,
        Self::ControlPanel,
        Self::DeviceManager,
        Self::AutoUpdate,
    ];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Documents => tr(lang, TextKey::StartDocuments),
            Self::Computer => tr(lang, TextKey::DesktopComputer),
            Self::ControlPanel => tr(lang, TextKey::DesktopControlPanel),
            Self::DeviceManager => tr(lang, TextKey::DesktopDeviceManager),
            Self::AutoUpdate => match lang {
                Language::Korean => "자동 업데이트",
                Language::English => "Astralis Update",
            },
        }
    }

    pub const fn target_app(self) -> DesktopAppId {
        match self {
            Self::Documents | Self::Computer => DesktopAppId::Explorer,
            Self::ControlPanel => DesktopAppId::ControlPanel,
            Self::DeviceManager => DesktopAppId::DeviceManager,
            Self::AutoUpdate => DesktopAppId::AutoUpdate,
        }
    }
}

/// Computed screen-space rectangles for every interactive part of [`StartMenu`].
#[derive(Debug, Clone)]
pub struct StartMenuLayout {
    pub bounds: Rect,
    pub left_col: Rect,
    pub right_col: Rect,
    pub app_rows: Vec<(DesktopAppId, Rect)>,
    pub search_box: Rect,
    pub avatar: Rect,
    pub quick_links: Vec<(StartQuickLink, Rect)>,
    pub shutdown_btn: Rect,
    pub restart_btn: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum StartHover {
    #[default]
    None,
    AppRow(usize),
    QuickLink(StartQuickLink),
    SearchBox,
    ShutdownBtn,
    RestartBtn,
}

/// Stateful Windows 7 Two-Column Aero Glass Start Menu.
#[derive(Debug, Clone)]
pub struct StartMenu {
    open: bool,
    search_text: String,
    ime: HangulIme,
    selected_idx: usize,
    hover: StartHover,
}

impl Default for StartMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl StartMenu {
    /// Creates a new closed Start Menu with Korean 2-Beolsik IME ready for live search.
    pub fn new() -> Self {
        Self {
            open: false,
            search_text: String::new(),
            ime: HangulIme::new(),
            selected_idx: 0,
            hover: StartHover::None,
        }
    }

    /// Returns `true` if the Start Menu popup is currently open.
    #[inline]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the Start Menu, resets previous search text, and syncs IME mode.
    pub fn open(&mut self, ime_hangul: bool) {
        self.open = true;
        self.search_text.clear();
        self.ime.reset();
        self.ime.set_mode(if ime_hangul {
            ImeMode::Hangul
        } else {
            ImeMode::English
        });
        self.selected_idx = 0;
        self.hover = StartHover::None;
    }

    /// Closes the Start Menu and clears any active search composition.
    pub fn close(&mut self) {
        self.open = false;
        self.search_text.clear();
        self.ime.reset();
        self.selected_idx = 0;
        self.hover = StartHover::None;
    }

    /// Toggles the Start Menu open/closed.
    pub fn toggle(&mut self, ime_hangul: bool) {
        if self.open {
            self.close();
        } else {
            self.open(ime_hangul);
        }
    }

    /// Syncs the search box's Korean/English IME mode.
    pub fn set_ime_mode(&mut self, hangul: bool) {
        if let Some(ch) = self.ime.set_mode(if hangul {
            ImeMode::Hangul
        } else {
            ImeMode::English
        }) {
            self.search_text.push(ch);
        }
    }

    /// Sets the live search query directly (commits & clears any active IME preedit).
    pub fn set_search_query(&mut self, query: &str) {
        self.ime.reset();
        self.search_text.clear();
        self.search_text.push_str(query);
        self.selected_idx = 0;
    }

    /// Clears the live search box.
    pub fn clear_search(&mut self) {
        self.ime.reset();
        self.search_text.clear();
        self.selected_idx = 0;
    }

    /// Returns the full live search query including any currently composing Hangul syllable.
    pub fn search_query(&self) -> String {
        let mut s = self.search_text.clone();
        if let Some(comp) = self.ime.composing_char() {
            s.push(comp);
        }
        s
    }

    /// Returns the list of core apps matching the current live search query (Korean or English).
    pub fn filtered_apps(&self) -> Vec<DesktopAppId> {
        let query = self.search_query();
        DesktopAppId::ALL
            .iter()
            .copied()
            .filter(|app| app.matches_query(&query))
            .collect()
    }

    /// Computes outer Start Menu bounding rectangle anchored above the Start Orb.
    pub fn bounds(&self, screen_w: u32, screen_h: u32, taskbar_h: u32) -> Rect {
        let work_h = screen_h.saturating_sub(taskbar_h);
        let menu_w = 418u32.min(screen_w.saturating_sub(8)).max(280);
        let menu_h = 472u32.min(work_h.saturating_sub(8)).max(240);
        let x = 4i32;
        let y = (work_h as i32 - menu_h as i32 - 2).max(2);
        Rect::new(x, y, menu_w, menu_h)
    }

    /// Computes full screen-space layout for all Start Menu items, search box, quick links, and power buttons.
    pub fn layout(&self, screen_w: u32, screen_h: u32, taskbar_h: u32) -> StartMenuLayout {
        let bounds = self.bounds(screen_w, screen_h, taskbar_h);
        let pad = 9i32;
        let col_gap = 8i32;
        let right_w = 156u32.min(bounds.w / 3 + 20);
        let left_w = bounds
            .w
            .saturating_sub(right_w + (pad * 2 + col_gap) as u32);
        let col_h = bounds.h.saturating_sub((pad * 2) as u32);

        let left_col = Rect::new(bounds.x + pad, bounds.y + pad, left_w, col_h);
        let right_col = Rect::new(
            left_col.right() + col_gap,
            bounds.y + pad,
            right_w,
            col_h,
        );

        // Search box pinned at bottom of left column
        let search_h = 28u32;
        let search_box = Rect::new(
            left_col.x + 8,
            left_col.bottom() - search_h as i32 - 8,
            left_col.w.saturating_sub(16),
            search_h,
        );

        // App list inside left column above search box
        let apps = self.filtered_apps();
        let list_top = left_col.y + 28;
        let list_avail_h = (search_box.y - 8 - list_top).max(0) as u32;
        let row_h = (list_avail_h / 8).clamp(26, 44);
        let mut app_rows = Vec::with_capacity(apps.len());
        for (idx, app) in apps.into_iter().enumerate() {
            let ry = list_top + (idx as i32) * (row_h as i32);
            if ry + row_h as i32 <= search_box.y - 4 {
                app_rows.push((
                    app,
                    Rect::new(
                        left_col.x + 6,
                        ry,
                        left_col.w.saturating_sub(12),
                        row_h.saturating_sub(2),
                    ),
                ));
            }
        }

        // Right column: glowing avatar at top, quick links in middle, split Power buttons at bottom
        let avatar_sz = 54u32;
        let avatar = Rect::new(
            right_col.x + (right_col.w as i32 - avatar_sz as i32) / 2,
            right_col.y + 8,
            avatar_sz,
            avatar_sz,
        );

        // Bottom split power buttons: [Shut Down] + [Restart]
        let btn_h = 28u32;
        let btn_y = right_col.bottom() - btn_h as i32 - 6;
        let btn_gap = 6u32;
        let shutdown_w = (right_col.w.saturating_sub(8 + btn_gap) * 56) / 100;
        let restart_w = right_col.w.saturating_sub(8 + btn_gap + shutdown_w);
        let shutdown_btn = Rect::new(right_col.x + 4, btn_y, shutdown_w, btn_h);
        let restart_btn = Rect::new(
            shutdown_btn.right() + btn_gap as i32,
            btn_y,
            restart_w,
            btn_h,
        );

        let ql_top = avatar.bottom() + 42;
        let ql_row_h = 34u32;
        let mut quick_links = Vec::with_capacity(StartQuickLink::ALL.len());
        for (idx, &link) in StartQuickLink::ALL.iter().enumerate() {
            let ly = ql_top + (idx as i32) * (ql_row_h as i32);
            if ly + (ql_row_h as i32) <= shutdown_btn.y - 10 {
                quick_links.push((
                    link,
                    Rect::new(
                        right_col.x + 4,
                        ly,
                        right_col.w.saturating_sub(8),
                        ql_row_h.saturating_sub(4),
                    ),
                ));
            }
        }

        StartMenuLayout {
            bounds,
            left_col,
            right_col,
            app_rows,
            search_box,
            avatar,
            quick_links,
            shutdown_btn,
            restart_btn,
        }
    }

    /// Renders the two-column Windows 7 Aero Glass Start Menu onto `canvas`.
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
        tick: u64,
    ) {
        if !self.open {
            return;
        }
        let w = canvas.width();
        let h = canvas.height();
        let palette = AeroPalette::from_theme(theme);
        let lay = self.layout(w, h, taskbar_h);
        let lang = status.language;

        // 1. Outer translucent dark Aero glass Start Menu shell
        let shell_opts = AeroGlassOptions {
            theme,
            blur_radius,
            opacity: opacity.max(175),
            r_tl: 9,
            r_tr: 9,
            r_br: 4,
            r_bl: 4,
            focused: true,
            draw_shadow: true,
            draw_reflections: true,
            draw_borders: true,
            custom_tint: Some(palette.taskbar_tint),
        };
        draw_aero_glass_panel_ex(canvas, lay.bounds, shell_opts);

        // 2. Left white-frosted column
        canvas.fill_rounded_gradient_v(lay.left_col, 6, 0xF6FF_FFFF, 0xECF0_F5FA);
        canvas.stroke_rounded_rect(lay.left_col, 6, 0xC08A_A4BE);

        // Left column caption header
        let has_query = !self.search_query().trim().is_empty();
        let header_lbl = if has_query {
            match lang {
                Language::Korean => "검색 결과",
                Language::English => "Search Results",
            }
        } else {
            tr(lang, TextKey::StartPinnedApps)
        };
        canvas.draw_text_clipped(
            font,
            12,
            Rect::new(lay.left_col.x + 10, lay.left_col.y + 6, lay.left_col.w.saturating_sub(20), 18),
            lay.left_col.x + 10,
            lay.left_col.y + 7,
            header_lbl,
            0xFF42_5B78,
        );
        draw_aero_separator(
            canvas,
            lay.left_col.x + 8,
            lay.left_col.y + 24,
            lay.left_col.w.saturating_sub(16),
            false,
        );

        // Filtered app rows
        if lay.app_rows.is_empty() {
            let empty_msg = match lang {
                Language::Korean => "일치하는 프로그램이 없습니다.",
                Language::English => "No matching programs found.",
            };
            canvas.draw_text_clipped(
                font,
                13,
                lay.left_col.inset(12, 34),
                lay.left_col.x + 14,
                lay.left_col.y + 44,
                empty_msg,
                0xFF68_788A,
            );
        } else {
            for (idx, &(app, row_rect)) in lay.app_rows.iter().enumerate() {
                let hovered = self.hover == StartHover::AppRow(idx);
                let selected = has_query && idx == self.selected_idx
                    || (!has_query && idx == self.selected_idx && self.hover == StartHover::None);

                if hovered || selected {
                    canvas.fill_rounded_gradient_v(row_rect, 4, 0xFFE8_F5FF, 0xFFC6_E4FD);
                    canvas.stroke_rounded_rect(row_rect, 4, 0xFF7A_B6E8);
                    let inner = row_rect.inset(1, 1);
                    if !inner.is_empty() {
                        canvas.stroke_rounded_rect(inner, 3, 0x98FF_FFFF);
                    }
                }

                // Crisp 26x26 procedural app icon
                let icon_sz = (row_rect.h.saturating_sub(8)).clamp(18, 28);
                let icon_rect = Rect::new(
                    row_rect.x + 7,
                    row_rect.y + ((row_rect.h as i32 - icon_sz as i32) / 2),
                    icon_sz,
                    icon_sz,
                );
                draw_app_icon(canvas, app, icon_rect);

                // Localized app label
                let name = app.name(lang);
                let (_, th) = font.measure_str(14, name);
                let tx = icon_rect.right() + 9;
                let ty = row_rect.y + ((row_rect.h as i32 - th as i32) / 2);
                let text_clip = Rect::from_ltrb(tx, row_rect.y, row_rect.right() - 6, row_rect.bottom());
                canvas.draw_text_clipped(
                    font,
                    14,
                    text_clip,
                    tx,
                    ty,
                    name,
                    if hovered || selected { 0xFF0A_2442 } else { 0xFF14_1E2B },
                );
            }
        }

        // Bottom Live Search Box (with Korean HangulIme preedit & magnifying glass)
        let caret_visible = (tick / 24).is_multiple_of(2);
        draw_aero_text_input(
            canvas,
            lay.search_box,
            &self.search_text,
            self.ime.composing_char(),
            tr(lang, TextKey::StartSearchPlaceholder),
            true,
            caret_visible,
            font,
        );
        let mag_rect = Rect::new(
            lay.search_box.right() - 24,
            lay.search_box.y + 4,
            20,
            lay.search_box.h.saturating_sub(8),
        );
        draw_search_magnifier(canvas, mag_rect, 0xFF48_6888);

        // 3. Right translucent dark-glass column
        // Subtle inset shade behind right column
        canvas.fill_rounded_rect(lay.right_col, 6, 0x2604_1020);
        // Glowing Windows 7 user avatar & username
        draw_user_avatar(canvas, lay.avatar, theme, false);

        let uname = if status.username.is_empty() {
            "user"
        } else {
            status.username.as_str()
        };
        let (uw, uh) = font.measure_str(14, uname);
        let ux = lay.right_col.x + (lay.right_col.w as i32 - uw as i32) / 2;
        let uy = lay.avatar.bottom() + 6;
        canvas.draw_text_glow(font, 14, ux, uy, uname, 0xFFFF_FFFF, 0x5510_243C);

        let sub = if status.is_live_mode {
            "Live Mode"
        } else {
            status.hostname.as_str()
        };
        let (sw_px, _) = font.measure_str(12, sub);
        let sub_x = lay.right_col.x + (lay.right_col.w as i32 - sw_px as i32) / 2;
        canvas.draw_text_clipped(
            font,
            12,
            lay.right_col.inset(4, 2),
            sub_x,
            uy + uh as i32 + 1,
            sub,
            0xB8CC_E4F8,
        );

        draw_aero_separator(
            canvas,
            lay.right_col.x + 8,
            lay.avatar.bottom() + 36,
            lay.right_col.w.saturating_sub(16),
            false,
        );

        // Quick links
        for &(link, link_rect) in &lay.quick_links {
            let hovered = self.hover == StartHover::QuickLink(link);
            if hovered {
                canvas.fill_rounded_gradient_v(link_rect, 4, 0x8068_B8F8, 0x7026_70B8);
                canvas.stroke_rounded_rect(link_rect, 4, 0x98C4_E8FF);
            }
            let lbl = link.label(lang);
            let (_, th) = font.measure_str(13, lbl);
            let ty = link_rect.y + ((link_rect.h as i32 - th as i32) / 2);
            let clip = link_rect.inset(8, 1);
            canvas.draw_text_clipped(font, 13, clip, link_rect.x + 10, ty, lbl, 0xF6FF_FFFF);

            // Glowing update availability dot on AutoUpdate quick link
            if link == StartQuickLink::AutoUpdate && status.update_available.is_some() {
                canvas.draw_circle_aa(
                    link_rect.right() - 10,
                    link_rect.y + (link_rect.h as i32) / 2,
                    4,
                    0xFFFF_B830,
                );
            }
        }

        // Bottom glossy split Power buttons: Shut Down + Restart
        draw_aero_separator(
            canvas,
            lay.right_col.x + 8,
            lay.shutdown_btn.y - 7,
            lay.right_col.w.saturating_sub(16),
            false,
        );
        draw_start_power_btn(
            canvas,
            lay.shutdown_btn,
            tr(lang, TextKey::PowerShutDown),
            self.hover == StartHover::ShutdownBtn,
            true,
            font,
        );
        draw_start_power_btn(
            canvas,
            lay.restart_btn,
            tr(lang, TextKey::PowerRestart),
            self.hover == StartHover::RestartBtn,
            false,
            font,
        );
    }

    /// Updates Start Menu hover state for cursor at `(x, y)`. Returns `true` if inside Start Menu.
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
            self.hover = StartHover::None;
            return false;
        }
        self.hover = hit_test_start(&lay, x, y);
        true
    }

    /// Handles a mouse click at `(x, y)` inside the Start Menu.
    /// Returns `Some(event)` if handled inside bounds, or `None` if outside bounds.
    pub fn on_click(
        &mut self,
        x: i32,
        y: i32,
        screen_w: u32,
        screen_h: u32,
        taskbar_h: u32,
    ) -> Option<DesktopEvent> {
        if !self.open {
            return None;
        }
        let lay = self.layout(screen_w, screen_h, taskbar_h);
        if !lay.bounds.contains(x, y) {
            return None;
        }

        match hit_test_start(&lay, x, y) {
            StartHover::AppRow(idx) => {
                if let Some(&(app, _)) = lay.app_rows.get(idx) {
                    self.close();
                    return Some(DesktopEvent::LaunchApp(app));
                }
            }
            StartHover::QuickLink(link) => {
                self.close();
                return Some(DesktopEvent::LaunchApp(link.target_app()));
            }
            StartHover::ShutdownBtn => {
                self.close();
                return Some(DesktopEvent::Shutdown);
            }
            StartHover::RestartBtn => {
                self.close();
                return Some(DesktopEvent::Reboot);
            }
            StartHover::SearchBox | StartHover::None => {}
        }
        Some(DesktopEvent::None)
    }

    /// Handles keyboard input while the Start Menu is open (live Korean/English search,
    /// Up/Down selection, Enter to launch, Escape to clear/close, HangulToggle).
    pub fn handle_key(
        &mut self,
        code: KeyCode,
        ch: Option<char>,
        modifiers: Modifiers,
    ) -> Option<DesktopEvent> {
        if !self.open {
            return None;
        }
        match code {
            KeyCode::Escape => {
                if !self.search_text.is_empty() || self.ime.is_composing() {
                    self.clear_search();
                } else {
                    self.close();
                }
                Some(DesktopEvent::None)
            }
            KeyCode::Enter => {
                if let Some(flushed) = self.ime.flush() {
                    self.search_text.push(flushed);
                }
                let apps = self.filtered_apps();
                if let Some(&app) = apps.get(self.selected_idx).or_else(|| apps.first()) {
                    self.close();
                    Some(DesktopEvent::LaunchApp(app))
                } else {
                    Some(DesktopEvent::None)
                }
            }
            KeyCode::ArrowDown => {
                let count = self.filtered_apps().len();
                if count > 0 {
                    self.selected_idx = (self.selected_idx + 1) % count;
                }
                Some(DesktopEvent::None)
            }
            KeyCode::ArrowUp => {
                let count = self.filtered_apps().len();
                if count > 0 {
                    self.selected_idx = (self.selected_idx + count - 1) % count;
                }
                Some(DesktopEvent::None)
            }
            KeyCode::HangulToggle => {
                let out = self.ime.process_key(code, ch, modifiers);
                if !out.committed.is_empty() {
                    self.search_text.push_str(&out.committed);
                }
                Some(DesktopEvent::ToggleIme)
            }
            KeyCode::Backspace => {
                let out = self.ime.process_backspace();
                if out.delete_backward {
                    self.search_text.pop();
                }
                self.clamp_selection();
                Some(DesktopEvent::None)
            }
            _ => {
                if modifiers.ctrl || modifiers.alt || modifiers.super_key {
                    return Some(DesktopEvent::None);
                }
                if let Some(c) = ch {
                    if !c.is_control() {
                        // Direct non-ASCII Unicode (e.g., pre-composed Hangul sent in tests/IME)
                        // commits directly cleanly without mangling through 2-Beolsik ASCII lookup!
                        if !c.is_ascii() {
                            if let Some(flushed) = self.ime.flush() {
                                self.search_text.push(flushed);
                            }
                            self.search_text.push(c);
                        } else {
                            let out = self.ime.process_char(c);
                            if !out.committed.is_empty() {
                                self.search_text.push_str(&out.committed);
                            }
                        }
                        self.selected_idx = 0;
                    }
                }
                Some(DesktopEvent::None)
            }
        }
    }

    fn clamp_selection(&mut self) {
        let len = self.filtered_apps().len();
        if len == 0 {
            self.selected_idx = 0;
        } else if self.selected_idx >= len {
            self.selected_idx = len - 1;
        }
    }
}

fn hit_test_start(lay: &StartMenuLayout, x: i32, y: i32) -> StartHover {
    if lay.shutdown_btn.contains(x, y) {
        return StartHover::ShutdownBtn;
    }
    if lay.restart_btn.contains(x, y) {
        return StartHover::RestartBtn;
    }
    if lay.search_box.contains(x, y) {
        return StartHover::SearchBox;
    }
    for (idx, &(_, rect)) in lay.app_rows.iter().enumerate() {
        if rect.contains(x, y) {
            return StartHover::AppRow(idx);
        }
    }
    for &(link, rect) in &lay.quick_links {
        if rect.contains(x, y) {
            return StartHover::QuickLink(link);
        }
    }
    StartHover::None
}

fn draw_start_power_btn(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    label: &str,
    hovered: bool,
    primary_shutdown: bool,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }
    let r = 4u32;
    let half = (rect.h / 2).max(1);
    let top = Rect::new(rect.x, rect.y, rect.w, half);
    let bot = Rect::new(rect.x, rect.y + half as i32, rect.w, rect.h - half);
    let (t0, t1, b0, b1) = if primary_shutdown {
        if hovered {
            (0xE8F6_8E84, 0xE8D8_4236, 0xECBA_1E16, 0xECE0_4A3C)
        } else {
            (0xC076_8FA8, 0xC048_627A, 0xCC24_3C52, 0xCC3C_5A74)
        }
    } else if hovered {
        (0xD87A_C2F8, 0xD838_88CC, 0xDC1C_60A0, 0xDC42_94D6)
    } else {
        (0xB466_809A, 0xB43C_5670, 0xC01E_344A, 0xC032_506C)
    };
    canvas.fill_rounded_gradient_v_corners(top, r, r, 0, 0, t0, t1);
    canvas.fill_rounded_gradient_v_corners(bot, 0, 0, r, r, b0, b1);
    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, r.saturating_sub(1), 0x80FF_FFFF);
    }
    canvas.stroke_rounded_rect(rect, r, 0xC008_1420);

    let text_x_start = if primary_shutdown && rect.w >= 64 {
        draw_power_icon(canvas, rect.x + 11, rect.y + (rect.h as i32) / 2, 4, 0xFFFF_FFFF);
        rect.x + 19
    } else {
        rect.x + 3
    };
    let avail_w = (rect.right() - 3 - text_x_start).max(1);
    let (tw, th) = font.measure_str(12, label);
    let tx = text_x_start + ((avail_w - tw as i32) / 2).max(0);
    let ty = rect.y + ((rect.h as i32 - th as i32) / 2);
    let clip = Rect::from_ltrb(text_x_start, rect.y + 1, rect.right() - 2, rect.bottom() - 1);
    canvas.draw_text_clipped(font, 12, clip, tx, ty, label, 0xFFFF_FFFF);
}
