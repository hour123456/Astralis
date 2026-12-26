//! Desktop icons, frosted-glass Desktop Context Menu (`ContextMenu`), and the main
//! Windows Vista / Windows 7 Aero Desktop shell compositor & input coordinator (`AeroDesktop`).

use alloc::string::String;
use alloc::vec::Vec;
use aero_wm::{
    draw_aero_cursor, draw_aero_glass_panel_ex, draw_aero_separator, tr, AeroDwm,
    AeroGlassOptions, Canvas, Rect, TextKey, WindowHit, WindowId, WmEvent,
};
use astralis_abi::{
    AeroThemeColor, InputEvent, KeyCode, Language, MouseButtons, SystemTime,
};
use astralis_font::FontRenderer;

use crate::icons::draw_app_icon;
use crate::login::LoginScreen;
use crate::start_menu::StartMenu;
use crate::taskbar::{CalendarPopup, Taskbar, TaskbarAction, TaskbarLayout};
use crate::types::{DesktopAppId, DesktopEvent, DesktopStatusInfo, TASKBAR_HEIGHT};

/// Maximum tick delta between two clicks on the same desktop icon to trigger a double-click launch.
const DOUBLE_CLICK_TICK_WINDOW: u64 = 600;

// ============================================================================
// Frosted-Glass Desktop Context Menu
// ============================================================================

/// Action entry shown inside the right-click Desktop Context Menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuAction {
    Refresh,
    Personalize,
    OpenTerminal,
    DeviceManager,
    AutoUpdate,
}

impl ContextMenuAction {
    pub const ALL: [Self; 5] = [
        Self::Refresh,
        Self::Personalize,
        Self::OpenTerminal,
        Self::DeviceManager,
        Self::AutoUpdate,
    ];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Refresh => tr(lang, TextKey::BtnRefresh),
            Self::Personalize => match lang {
                Language::Korean => "개인 설정",
                Language::English => "Personalize",
            },
            Self::OpenTerminal => match lang {
                Language::Korean => "터미널 열기",
                Language::English => "Open Terminal",
            },
            Self::DeviceManager => tr(lang, TextKey::DesktopDeviceManager),
            Self::AutoUpdate => match lang {
                Language::Korean => "자동 업데이트",
                Language::English => "Auto Update",
            },
        }
    }

    pub const fn target_app(self) -> Option<DesktopAppId> {
        match self {
            Self::Refresh => None,
            Self::Personalize => Some(DesktopAppId::ControlPanel),
            Self::OpenTerminal => Some(DesktopAppId::Terminal),
            Self::DeviceManager => Some(DesktopAppId::DeviceManager),
            Self::AutoUpdate => Some(DesktopAppId::AutoUpdate),
        }
    }
}

/// Frosted-glass right-click Desktop Context Menu.
#[derive(Debug, Clone)]
pub struct ContextMenu {
    open: bool,
    anchor_x: i32,
    anchor_y: i32,
    hover_idx: Option<usize>,
}

impl Default for ContextMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl ContextMenu {
    pub fn new() -> Self {
        Self {
            open: false,
            anchor_x: 0,
            anchor_y: 0,
            hover_idx: None,
        }
    }

    #[inline]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    pub fn open_at(&mut self, x: i32, y: i32) {
        self.open = true;
        self.anchor_x = x;
        self.anchor_y = y;
        self.hover_idx = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hover_idx = None;
    }

    /// Computes clamped bounding rectangle inside the desktop work area.
    pub fn bounds(&self, screen_w: u32, screen_h: u32, taskbar_h: u32) -> Rect {
        let w = 200u32;
        let h = 158u32;
        let max_x = (screen_w as i32 - w as i32 - 6).max(4);
        let max_y = (screen_h.saturating_sub(taskbar_h) as i32 - h as i32 - 6).max(4);
        let x = self.anchor_x.clamp(4, max_x);
        let y = self.anchor_y.clamp(4, max_y);
        Rect::new(x, y, w, h)
    }

    /// Returns screen-space row rectangles paired with their [`ContextMenuAction`].
    pub fn item_rects(
        &self,
        screen_w: u32,
        screen_h: u32,
        taskbar_h: u32,
    ) -> Vec<(ContextMenuAction, Rect)> {
        let b = self.bounds(screen_w, screen_h, taskbar_h);
        let mut out = Vec::with_capacity(ContextMenuAction::ALL.len());
        let mut y = b.y + 7;
        for (idx, &action) in ContextMenuAction::ALL.iter().enumerate() {
            if idx == 1 {
                y += 7; // Space for etched separator after "Refresh"
            }
            out.push((
                action,
                Rect::new(b.x + 6, y, b.w.saturating_sub(12), 26),
            ));
            y += 28;
        }
        out
    }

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
        let b = self.bounds(screen_w, screen_h, taskbar_h);
        if !b.contains(x, y) {
            self.hover_idx = None;
            return false;
        }
        let items = self.item_rects(screen_w, screen_h, taskbar_h);
        self.hover_idx = items.iter().position(|&(_, r)| r.contains(x, y));
        true
    }

    pub fn on_click(
        &mut self,
        x: i32,
        y: i32,
        screen_w: u32,
        screen_h: u32,
        taskbar_h: u32,
    ) -> Option<ContextMenuAction> {
        if !self.open {
            return None;
        }
        let b = self.bounds(screen_w, screen_h, taskbar_h);
        if !b.contains(x, y) {
            return None;
        }
        let items = self.item_rects(screen_w, screen_h, taskbar_h);
        for (action, rect) in items {
            if rect.contains(x, y) {
                self.close();
                return Some(action);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        canvas: &mut Canvas<'_>,
        font: &FontRenderer<'_>,
        lang: Language,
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
        let b = self.bounds(w, h, taskbar_h);

        // Frosted light Aero glass menu frame
        let opts = AeroGlassOptions {
            theme,
            blur_radius: blur_radius.min(5),
            opacity: opacity.min(140),
            r_tl: 6,
            r_tr: 6,
            r_br: 6,
            r_bl: 6,
            focused: true,
            draw_shadow: true,
            draw_reflections: true,
            draw_borders: true,
            custom_tint: Some(0xD8F2_F7FC),
        };
        draw_aero_glass_panel_ex(canvas, b, opts);

        let items = self.item_rects(w, h, taskbar_h);
        for (idx, &(action, rect)) in items.iter().enumerate() {
            if idx == 1 {
                draw_aero_separator(canvas, b.x + 10, rect.y - 4, b.w.saturating_sub(20), false);
            }
            let hovered = self.hover_idx == Some(idx);
            if hovered {
                canvas.fill_rounded_gradient_v(rect, 3, 0xFFE6_F4FF, 0xFFC0_E2FC);
                canvas.stroke_rounded_rect(rect, 3, 0xFF72_B0E4);
            }
            if let Some(app) = action.target_app() {
                draw_app_icon(canvas, app, Rect::new(rect.x + 5, rect.y + 5, 16, 16));
            } else {
                // Crisp refresh circular icon for "새로 고침 / Refresh"
                let cx = rect.x + 13;
                let cy = rect.y + 13;
                canvas.stroke_circle_aa(cx, cy, 5, 0xFF28_7CC4);
                canvas.draw_line(cx + 3, cy - 5, cx + 6, cy - 2, 0xFF28_7CC4);
            }
            let lbl = action.label(lang);
            let (_, th) = font.measure_str(13, lbl);
            let ty = rect.y + (rect.h as i32 - th as i32) / 2;
            let clip = Rect::from_ltrb(rect.x + 26, rect.y, rect.right() - 4, rect.bottom());
            canvas.draw_text_clipped(
                font,
                13,
                clip,
                rect.x + 28,
                ty,
                lbl,
                if hovered { 0xFF0A_2442 } else { 0xFF16_202E },
            );
        }
    }
}

// ============================================================================
// Main AeroDesktop Compositor & Input Coordinator
// ============================================================================

/// Complete Windows Vista / Windows 7 Aero Desktop Shell & Login Screen coordinator.
pub struct AeroDesktop {
    pub dwm: AeroDwm,
    pub login: LoginScreen,
    window_apps: Vec<(WindowId, DesktopAppId)>,
    pub start_menu: StartMenu,
    pub taskbar: Taskbar,
    pub calendar: CalendarPopup,
    pub context_menu: ContextMenu,
    selected_icon: Option<DesktopAppId>,
    hover_icon: Option<DesktopAppId>,
    desktop_icons_focused: bool,
    last_icon_click: Option<(DesktopAppId, u64)>,
    cursor_x: i32,
    cursor_y: i32,
    mouse_buttons: MouseButtons,
    mouse_captured_app: Option<WindowId>,
    show_desktop_active: bool,
    show_desktop_hidden: Vec<WindowId>,
    cascade_index: u32,
}

impl AeroDesktop {
    /// Creates a new Windows Vista/7 Aero Desktop compositor at `(width, height)` with `theme`.
    pub fn new(width: u32, height: u32, theme: AeroThemeColor) -> Self {
        Self {
            dwm: AeroDwm::new(width, height, TASKBAR_HEIGHT, theme),
            login: LoginScreen::new(),
            window_apps: Vec::new(),
            start_menu: StartMenu::new(),
            taskbar: Taskbar::new(),
            calendar: CalendarPopup::new(),
            context_menu: ContextMenu::new(),
            selected_icon: None,
            hover_icon: None,
            desktop_icons_focused: false,
            last_icon_click: None,
            cursor_x: (width / 2) as i32,
            cursor_y: (height / 2) as i32,
            mouse_buttons: MouseButtons::default(),
            mouse_captured_app: None,
            show_desktop_active: false,
            show_desktop_hidden: Vec::new(),
            cascade_index: 0,
        }
    }

    /// Bypasses the Aero Login Screen directly into the Desktop (for Live Desktop entry).
    pub fn bypass_login(&mut self) {
        self.login.bypass_login();
        self.dwm.wm.damage_mut().mark_full_dirty();
    }

    /// Returns `true` if the desktop shell is unlocked and active.
    #[inline]
    pub const fn is_logged_in(&self) -> bool {
        self.login.is_logged_in()
    }

    /// Locks the desktop and returns to the Aero Logon Screen.
    pub fn lock(&mut self) {
        self.start_menu.close();
        self.calendar.close();
        self.context_menu.close();
        self.taskbar.clear_peek();
        self.login.lock();
        self.dwm.wm.damage_mut().mark_full_dirty();
    }

    /// Opens a new managed Aero window for `app` with `title` and dimensions `(w, h)`,
    /// placing it cleanly cascaded inside the desktop work area.
    pub fn open_window(
        &mut self,
        app: DesktopAppId,
        title: impl Into<String>,
        w: u32,
        h: u32,
    ) -> WindowId {
        let work = self.dwm.wm.work_area();
        let win_w = w.clamp(240, work.w.max(240));
        let win_h = h.clamp(160, work.h.max(160));

        // Stagger windows cleanly like Windows 7 while keeping clear of the left desktop icon column.
        let step = (self.cascade_index % 6) as i32;
        self.cascade_index = self.cascade_index.wrapping_add(1);
        let base_x = 128 + step * 32;
        let base_y = 36 + step * 28;
        let max_x = (work.w as i32 - win_w as i32 - 8).max(8);
        let max_y = (work.h as i32 - win_h as i32 - 8).max(8);
        let x = base_x.clamp(8, max_x);
        let y = base_y.clamp(8, max_y);

        let id = self
            .dwm
            .wm
            .create_window(app.slug(), title, Rect::new(x, y, win_w, win_h));
        self.window_apps.push((id, app));
        self.show_desktop_active = false;
        self.show_desktop_hidden.clear();
        self.desktop_icons_focused = false;
        self.start_menu.close();
        self.context_menu.close();
        self.calendar.close();
        id
    }

    /// Closes a managed window by [`WindowId`] and unregisters its app mapping.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        let closed = self.dwm.wm.close_window(id);
        if closed {
            self.window_apps.retain(|&(wid, _)| wid != id);
            self.show_desktop_hidden.retain(|&wid| wid != id);
            if self.mouse_captured_app == Some(id) {
                self.mouse_captured_app = None;
            }
            if self.taskbar.active_peek().is_some_and(|p| p.win_id == id) {
                self.taskbar.clear_peek();
            }
        }
        closed
    }

    /// Focuses and restores a managed window by [`WindowId`].
    pub fn focus_window(&mut self, id: WindowId) -> bool {
        let ok = self.dwm.wm.focus_window(id);
        if ok {
            self.desktop_icons_focused = false;
            self.show_desktop_active = false;
        }
        ok
    }

    /// Looks up the [`DesktopAppId`] associated with `id`.
    pub fn app_for_window(&self, id: WindowId) -> Option<DesktopAppId> {
        self.window_apps
            .iter()
            .find(|&&(wid, _)| wid == id)
            .map(|&(_, app)| app)
    }

    /// Returns all currently open [`WindowId`]s belonging to `app`.
    pub fn windows_for_app(&self, app: DesktopAppId) -> Vec<WindowId> {
        self.window_apps
            .iter()
            .filter(|&&(_, a)| a == app)
            .map(|&(wid, _)| wid)
            .collect()
    }

    /// Returns all open `(WindowId, DesktopAppId)` pairs.
    pub fn open_windows(&self) -> &[(WindowId, DesktopAppId)] {
        &self.window_apps
    }

    /// Toggles the two-column Aero Start Menu open or closed.
    pub fn toggle_start_menu(&mut self) {
        self.calendar.close();
        self.context_menu.close();
        self.taskbar.clear_peek();
        self.start_menu.toggle(true);
        self.dwm.wm.damage_mut().mark_full_dirty();
    }

    /// Opens the Start Menu directly (with explicit `ime_hangul` state).
    pub fn open_start_menu(&mut self, ime_hangul: bool) {
        self.calendar.close();
        self.context_menu.close();
        self.taskbar.clear_peek();
        self.start_menu.open(ime_hangul);
        self.dwm.wm.damage_mut().mark_full_dirty();
    }

    /// Closes the Start Menu if open.
    pub fn close_start_menu(&mut self) {
        if self.start_menu.is_open() {
            self.start_menu.close();
            self.dwm.wm.damage_mut().mark_full_dirty();
        }
    }

    /// Toggles the frosted-glass Aero Calendar popup anchored above the taskbar clock.
    pub fn toggle_calendar(&mut self, today: SystemTime) {
        self.start_menu.close();
        self.context_menu.close();
        self.taskbar.clear_peek();
        self.calendar.toggle(today);
        self.dwm.wm.damage_mut().mark_full_dirty();
    }

    /// Toggles Windows 7 Show Desktop: minimizes all currently visible windows, or restores them.
    pub fn toggle_show_desktop(&mut self) {
        self.start_menu.close();
        self.calendar.close();
        self.context_menu.close();
        self.taskbar.clear_peek();

        let visible_ids: Vec<WindowId> = self
            .dwm
            .wm
            .windows()
            .iter()
            .filter(|w| w.is_visible_on_desktop())
            .map(|w| w.id)
            .collect();

        if !visible_ids.is_empty() {
            self.show_desktop_hidden = visible_ids.clone();
            for id in visible_ids {
                self.dwm.wm.minimize_window(id);
            }
            self.show_desktop_active = true;
        } else if !self.show_desktop_hidden.is_empty() {
            let restore_list = core::mem::take(&mut self.show_desktop_hidden);
            for id in restore_list {
                self.dwm.wm.restore_window(id);
            }
            if let Some(top_id) = self.dwm.wm.windows().last().map(|w| w.id) {
                self.dwm.wm.focus_window(top_id);
            }
            self.show_desktop_active = false;
        } else {
            // If all windows were individually minimized before Show Desktop, restore all.
            let all_ids: Vec<WindowId> = self.dwm.wm.windows().iter().map(|w| w.id).collect();
            for id in &all_ids {
                self.dwm.wm.restore_window(*id);
            }
            if let Some(&last_id) = all_ids.last() {
                self.dwm.wm.focus_window(last_id);
            }
            self.show_desktop_active = false;
        }
    }

    #[inline]
    pub const fn is_show_desktop_active(&self) -> bool {
        self.show_desktop_active
    }

    /// Switches the active Aero glass theme & Aurora wallpaper palette immediately.
    pub fn set_theme(&mut self, theme: AeroThemeColor) {
        self.dwm.set_theme(theme);
    }

    /// Sets the frosted glass blur radius (`0..=24`).
    pub fn set_blur(&mut self, radius: u32) {
        self.dwm.set_blur_radius(radius);
    }

    /// Sets the Aero glass tint opacity (`0..=255`).
    pub fn set_opacity(&mut self, opacity: u8) {
        self.dwm.set_glass_opacity(opacity);
    }

    #[inline]
    pub const fn theme(&self) -> AeroThemeColor {
        self.dwm.theme
    }

    #[inline]
    pub const fn blur_radius(&self) -> u32 {
        self.dwm.blur_radius
    }

    #[inline]
    pub const fn glass_opacity(&self) -> u8 {
        self.dwm.glass_opacity
    }

    /// Resizes the desktop surface, regenerating the Aurora wallpaper and clamping cursor/windows.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.dwm.resize(width, height);
        self.cursor_x = self.cursor_x.clamp(0, (width as i32 - 1).max(0));
        self.cursor_y = self.cursor_y.clamp(0, (height as i32 - 1).max(0));
    }

    #[inline]
    pub const fn screen_size(&self) -> (u32, u32) {
        self.dwm.wm.screen_size()
    }

    #[inline]
    pub const fn cursor_pos(&self) -> (i32, i32) {
        (self.cursor_x, self.cursor_y)
    }

    #[inline]
    pub const fn selected_desktop_icon(&self) -> Option<DesktopAppId> {
        self.selected_icon
    }

    /// Returns the screen-space tile [`Rect`] for a given desktop icon in the left icon grid.
    pub fn desktop_icon_rect(&self, app: DesktopAppId) -> Rect {
        let (_, sh) = self.dwm.wm.screen_size();
        desktop_icon_rect_for(app, sh.saturating_sub(TASKBAR_HEIGHT))
    }

    /// Computes the current [`TaskbarLayout`] snapshot (helpful for automation & UI hit inspection).
    pub fn taskbar_layout(&self, lang: Language) -> TaskbarLayout {
        let (sw, sh) = self.dwm.wm.screen_size();
        self.taskbar.layout(
            sw,
            sh,
            self.dwm.wm.windows(),
            &self.window_apps,
            self.dwm.wm.focused_id(),
            lang,
        )
    }

    /// Composites a complete Aero frame (`LoginScreen` or full Desktop Shell + Windows + Popups + Cursor)
    /// into `fb` (`width x height` tightly packed `0xAARRGGBB` pixels).
    #[allow(clippy::too_many_arguments)]
    pub fn render<F>(
        &mut self,
        fb: &mut [u32],
        width: u32,
        height: u32,
        font: &FontRenderer<'_>,
        status: &DesktopStatusInfo,
        tick: u64,
        mut draw_app_client: F,
    ) where
        F: FnMut(WindowId, DesktopAppId, &mut Canvas<'_>, Rect, bool),
    {
        if width == 0 || height == 0 {
            return;
        }
        if (width, height) != self.dwm.wm.screen_size() {
            self.resize(width, height);
        }

        let mut canvas = Canvas::from_tight(fb, width, height);
        let full = canvas.bounds();

        // 1. Cached Astralis Aurora wallpaper backdrop
        self.dwm.blit_wallpaper(&mut canvas, full);

        // 2. If locked, render the authentic Windows 7 Aero Logon Screen + cursor
        if !self.login.is_logged_in() {
            self.login.render(
                &mut canvas,
                font,
                status,
                self.dwm.theme,
                self.dwm.blur_radius,
                self.dwm.glass_opacity,
                tick,
            );
            draw_aero_cursor(&mut canvas, self.cursor_x, self.cursor_y);
            return;
        }

        // 3. Desktop icons column on left side
        self.render_desktop_icons(&mut canvas, font, status.language);

        // Subtle Live Mode badge in bottom-right corner above taskbar
        if status.is_live_mode {
            let wm_text = "Astralis OS 1.0 Live";
            let (tw, _) = font.measure_str(12, wm_text);
            let wx = (width as i32 - tw as i32 - 14).max(8);
            let wy = (height.saturating_sub(TASKBAR_HEIGHT) as i32 - 22).max(8);
            canvas.draw_text(font, 12, wx + 1, wy + 1, wm_text, 0x7000_0814);
            canvas.draw_text(font, 12, wx, wy, wm_text, 0xCCE8_F6FF);
        }

        // 4. Managed Aero Glass windows (painter's Z-order bottom-to-top)
        let focused_id = self.dwm.wm.focused_id();
        let windows_snapshot: Vec<_> = self.dwm.wm.windows().to_vec();
        for win in &windows_snapshot {
            if !win.is_visible_on_desktop() {
                continue;
            }
            let client = self.dwm.compose_window_frame(&mut canvas, win, font);
            if !client.is_empty() {
                if let Some(app) = self.app_for_window(win.id) {
                    let is_focused = focused_id == Some(win.id) && !self.desktop_icons_focused;
                    canvas.with_clip(client, |c| {
                        draw_app_client(win.id, app, c, client, is_focused);
                    });
                }
            }
        }

        // 5. Translucent Aero Snap preview outline while dragging near edges
        self.dwm.compose_snap_preview(&mut canvas);

        // 6. Desktop Context Menu (if open)
        self.context_menu.render(
            &mut canvas,
            font,
            status.language,
            self.dwm.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            TASKBAR_HEIGHT,
        );

        // 7. 40px Glossy Aero Glass Taskbar + Start Orb + System Tray
        self.taskbar.render(
            &mut canvas,
            font,
            status,
            self.dwm.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            self.dwm.wm.windows(),
            &self.window_apps,
            focused_id,
            self.start_menu.is_open(),
            self.calendar.is_open(),
            self.show_desktop_active,
            tick,
        );

        // 8. Aero Peek hover preview card (above taskbar)
        if !self.start_menu.is_open() && !self.calendar.is_open() {
            self.taskbar.render_peek(
                &mut canvas,
                font,
                self.dwm.theme,
                self.dwm.blur_radius,
                self.dwm.glass_opacity,
            );
        }

        // 9. Frosted-glass Aero Calendar Popup (above taskbar clock)
        self.calendar.render(
            &mut canvas,
            font,
            status,
            self.dwm.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            TASKBAR_HEIGHT,
        );

        // 10. Two-Column Aero Glass Start Menu (above Start Orb)
        self.start_menu.render(
            &mut canvas,
            font,
            status,
            self.dwm.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            TASKBAR_HEIGHT,
            tick,
        );

        // 11. Classic crisp white Windows Vista/7 Aero pointer cursor (always topmost)
        draw_aero_cursor(&mut canvas, self.cursor_x, self.cursor_y);
    }

    /// Processes an [`InputEvent`] across Login, Start Menu, Taskbar/Aero Peek/Calendar,
    /// Desktop Icons & Context Menu, Window Chrome/Snap, and focused app client areas.
    pub fn handle_input(
        &mut self,
        event: InputEvent,
        status: &DesktopStatusInfo,
        tick: u64,
    ) -> Vec<DesktopEvent> {
        let (sw, sh) = self.dwm.wm.screen_size();
        let mut events = Vec::new();

        // Keep cursor coordinates updated and clamped for all mouse events.
        let normalized_event = match event {
            InputEvent::MouseMove {
                x,
                y,
                dx,
                dy,
                absolute,
            } => {
                if absolute {
                    self.cursor_x = x.clamp(0, (sw as i32 - 1).max(0));
                    self.cursor_y = y.clamp(0, (sh as i32 - 1).max(0));
                } else {
                    self.cursor_x = self.cursor_x.saturating_add(dx).clamp(0, (sw as i32 - 1).max(0));
                    self.cursor_y = self.cursor_y.saturating_add(dy).clamp(0, (sh as i32 - 1).max(0));
                }
                InputEvent::MouseMove {
                    x: self.cursor_x,
                    y: self.cursor_y,
                    dx,
                    dy,
                    absolute: true,
                }
            }
            InputEvent::MouseButton { buttons, x, y } => {
                self.cursor_x = x.clamp(0, (sw as i32 - 1).max(0));
                self.cursor_y = y.clamp(0, (sh as i32 - 1).max(0));
                InputEvent::MouseButton {
                    buttons,
                    x: self.cursor_x,
                    y: self.cursor_y,
                }
            }
            InputEvent::MouseScroll { delta_y, x, y } => {
                self.cursor_x = x.clamp(0, (sw as i32 - 1).max(0));
                self.cursor_y = y.clamp(0, (sh as i32 - 1).max(0));
                InputEvent::MouseScroll {
                    delta_y,
                    x: self.cursor_x,
                    y: self.cursor_y,
                }
            }
            other => other,
        };

        // 1. Login Screen mode intercepts all events until signed in.
        if !self.login.is_logged_in() {
            if let InputEvent::MouseButton { buttons, .. } = normalized_event {
                self.mouse_buttons = buttons;
            }
            return self.login.handle_input(normalized_event, sw, sh);
        }

        // 2. Desktop Shell input routing
        match normalized_event {
            InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            } => {
                self.handle_key_down(code, ch, modifiers, status, &mut events);
            }
            InputEvent::KeyUp { code, modifiers } => {
                if !self.start_menu.is_open() && !self.desktop_icons_focused {
                    self.forward_to_focused_app(
                        InputEvent::KeyUp { code, modifiers },
                        &mut events,
                    );
                }
            }
            InputEvent::MouseMove { x, y, .. } => {
                self.handle_mouse_move(x, y, normalized_event, status, &mut events);
            }
            InputEvent::MouseButton { buttons, x, y } => {
                self.handle_mouse_button(buttons, x, y, status, tick, &mut events);
            }
            InputEvent::MouseScroll { delta_y, x, y } => {
                self.handle_mouse_scroll(delta_y, x, y, &mut events);
            }
            InputEvent::Tick { .. } => {}
        }

        events
    }

    fn handle_key_down(
        &mut self,
        code: KeyCode,
        ch: Option<char>,
        modifiers: astralis_abi::Modifiers,
        status: &DesktopStatusInfo,
        events: &mut Vec<DesktopEvent>,
    ) {
        // Super / Windows key toggles the Start Menu cleanly from anywhere!
        if matches!(code, KeyCode::LeftSuper | KeyCode::RightSuper) {
            if self.start_menu.is_open() {
                self.start_menu.close();
            } else {
                self.open_start_menu(status.ime_hangul);
            }
            return;
        }

        // Start Menu owns keyboard focus when open (live Korean/English search!)
        if self.start_menu.is_open() {
            if let Some(ev) = self.start_menu.handle_key(code, ch, modifiers) {
                if ev != DesktopEvent::None {
                    events.push(ev);
                }
            }
            return;
        }

        if code == KeyCode::Escape {
            if self.context_menu.is_open() {
                self.context_menu.close();
                return;
            }
            if self.calendar.is_open() {
                self.calendar.close();
                return;
            }
        }

        // Classic Alt+F4 closes focused window
        if modifiers.alt && code == KeyCode::F4 {
            if let Some(fid) = self.dwm.wm.focused_id() {
                let closable = self.dwm.wm.window(fid).is_some_and(|w| w.closable);
                if closable && self.close_window(fid) {
                    events.push(DesktopEvent::WindowClosed(fid));
                }
                return;
            }
        }

        // Desktop icon keyboard selection & Enter launch!
        if self.desktop_icons_focused || self.dwm.wm.focused_id().is_none() {
            match code {
                KeyCode::Enter => {
                    if let Some(app) = self.selected_icon {
                        events.push(DesktopEvent::LaunchApp(app));
                        return;
                    }
                }
                KeyCode::ArrowDown => {
                    let next = match self.selected_icon {
                        None => DesktopAppId::ALL[0],
                        Some(cur) => {
                            let idx = DesktopAppId::ALL
                                .iter()
                                .position(|&a| a == cur)
                                .unwrap_or(0);
                            DesktopAppId::ALL[(idx + 1) % DesktopAppId::ALL.len()]
                        }
                    };
                    self.selected_icon = Some(next);
                    self.desktop_icons_focused = true;
                    return;
                }
                KeyCode::ArrowUp => {
                    let prev = match self.selected_icon {
                        None => DesktopAppId::ALL[DesktopAppId::ALL.len() - 1],
                        Some(cur) => {
                            let idx = DesktopAppId::ALL
                                .iter()
                                .position(|&a| a == cur)
                                .unwrap_or(0);
                            DesktopAppId::ALL
                                [(idx + DesktopAppId::ALL.len() - 1) % DesktopAppId::ALL.len()]
                        }
                    };
                    self.selected_icon = Some(prev);
                    self.desktop_icons_focused = true;
                    return;
                }
                _ => {}
            }
        }

        // Hangul key updates shell tray status AND forwards to focused app so Notepad/Terminal toggle too.
        if code == KeyCode::HangulToggle {
            events.push(DesktopEvent::ToggleIme);
        }

        self.forward_to_focused_app(
            InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            },
            events,
        );
    }

    fn handle_mouse_move(
        &mut self,
        x: i32,
        y: i32,
        normalized_event: InputEvent,
        status: &DesktopStatusInfo,
        events: &mut Vec<DesktopEvent>,
    ) {
        let (sw, sh) = self.dwm.wm.screen_size();

        // 1. Active window drag or resize owns pointer motion exclusively
        if self.dwm.wm.is_dragging_or_resizing() {
            let _ = self.dwm.wm.on_mouse_move(x, y);
            return;
        }

        // 2. Active in-app mouse drag (e.g. slider/text selection) keeps forwarding to that app
        if let Some(cap_id) = self.mouse_captured_app {
            if let (Some(win), Some(app)) = (
                self.dwm.wm.window(cap_id),
                self.app_for_window(cap_id),
            ) {
                events.push(DesktopEvent::ForwardToApp {
                    win_id: cap_id,
                    app,
                    event: normalized_event,
                    client_rect: win.client_rect(),
                });
                return;
            }
            self.mouse_captured_app = None;
        }

        // 3. Popups
        if self
            .start_menu
            .on_mouse_move(x, y, sw, sh, TASKBAR_HEIGHT)
        {
            self.hover_icon = None;
            return;
        }
        if self.calendar.on_mouse_move(x, y, sw, sh, TASKBAR_HEIGHT) {
            self.hover_icon = None;
            return;
        }
        if self
            .context_menu
            .on_mouse_move(x, y, sw, sh, TASKBAR_HEIGHT)
        {
            self.hover_icon = None;
            return;
        }

        // 4. Taskbar & Aero Peek hover
        let suppress_peek = self.start_menu.is_open() || self.calendar.is_open();
        let on_taskbar = self.taskbar.on_mouse_move(
            x,
            y,
            sw,
            sh,
            self.dwm.wm.windows(),
            &self.window_apps,
            self.dwm.wm.focused_id(),
            status.language,
            suppress_peek,
        );
        if on_taskbar {
            self.hover_icon = None;
            return;
        }

        // 5. Window hover & client hover forwarding
        let _ = self.dwm.wm.on_mouse_move(x, y);
        match self.dwm.wm.hit_test(x, y) {
            WindowHit::Client(id) => {
                self.hover_icon = None;
                if let (Some(win), Some(app)) =
                    (self.dwm.wm.window(id), self.app_for_window(id))
                {
                    events.push(DesktopEvent::ForwardToApp {
                        win_id: id,
                        app,
                        event: normalized_event,
                        client_rect: win.client_rect(),
                    });
                }
            }
            WindowHit::None => {
                self.hover_icon = self.hit_test_desktop_icon(x, y);
            }
            _ => {
                self.hover_icon = None;
            }
        }
    }

    fn handle_mouse_button(
        &mut self,
        buttons: MouseButtons,
        x: i32,
        y: i32,
        status: &DesktopStatusInfo,
        tick: u64,
        events: &mut Vec<DesktopEvent>,
    ) {
        let prev = self.mouse_buttons;
        self.mouse_buttons = buttons;

        let left_pressed = buttons.left && !prev.left;
        let left_released = !buttons.left && prev.left;
        let right_pressed = buttons.right && !prev.right;
        let right_released = !buttons.right && prev.right;

        let (sw, sh) = self.dwm.wm.screen_size();

        // 1. Handle releases first for active WM drag/resize/caption press or in-app mouse capture
        if left_released || right_released {
            if let Some(cap_id) = self.mouse_captured_app.take() {
                if let (Some(win), Some(app)) = (
                    self.dwm.wm.window(cap_id),
                    self.app_for_window(cap_id),
                ) {
                    events.push(DesktopEvent::ForwardToApp {
                        win_id: cap_id,
                        app,
                        event: InputEvent::MouseButton { buttons, x, y },
                        client_rect: win.client_rect(),
                    });
                }
            }
            if left_released {
                let wm_ev = self.dwm.wm.on_mouse_up(x, y, true);
                if let WmEvent::Closed(id) = wm_ev {
                    self.window_apps.retain(|&(wid, _)| wid != id);
                    self.show_desktop_hidden.retain(|&wid| wid != id);
                    if self.taskbar.active_peek().is_some_and(|p| p.win_id == id) {
                        self.taskbar.clear_peek();
                    }
                    events.push(DesktopEvent::WindowClosed(id));
                }
            }
            return;
        }

        if !left_pressed && !right_pressed {
            return;
        }

        // 2. Start Menu click / outside-dismiss
        if self.start_menu.is_open() {
            if let Some(ev) = self.start_menu.on_click(x, y, sw, sh, TASKBAR_HEIGHT) {
                if ev != DesktopEvent::None {
                    events.push(ev);
                }
                return;
            }
            // Clicked outside Start Menu -> close it; consume if clicking Start Orb itself
            self.start_menu.close();
            let tb_lay = self.taskbar_layout(status.language);
            if tb_lay.start_orb_rect.contains(x, y) {
                return;
            }
        }

        // 3. Calendar Popup click / outside-dismiss
        if self.calendar.is_open() {
            if self
                .calendar
                .on_click(x, y, sw, sh, TASKBAR_HEIGHT, status.time)
            {
                return;
            }
            self.calendar.close();
            let tb_lay = self.taskbar_layout(status.language);
            if tb_lay.clock_rect.contains(x, y) {
                return;
            }
        }

        // 4. Context Menu click / outside-dismiss
        if self.context_menu.is_open() {
            if let Some(action) = self.context_menu.on_click(x, y, sw, sh, TASKBAR_HEIGHT) {
                match action.target_app() {
                    Some(app) => events.push(DesktopEvent::OpenDesktopContextAction(app)),
                    None => self.dwm.wm.damage_mut().mark_full_dirty(),
                }
                return;
            }
            self.context_menu.close();
        }

        // 5. Taskbar & Aero Peek clicks
        if let Some(action) = self.taskbar.on_click(
            x,
            y,
            right_pressed && !left_pressed,
            sw,
            sh,
            self.dwm.wm.windows(),
            &self.window_apps,
            self.dwm.wm.focused_id(),
            status.language,
        ) {
            self.apply_taskbar_action(action, status, events);
            return;
        }

        // 6. Managed Window clicks (caption buttons, titlebar drag, resize borders, client area)
        let prev_focused = self.dwm.wm.focused_id();
        let was_desktop_focused = self.desktop_icons_focused;
        let wm_ev = self.dwm.wm.on_mouse_down(x, y, left_pressed, right_pressed);
        match wm_ev {
            WmEvent::Focused(id) => {
                self.desktop_icons_focused = false;
                self.selected_icon = None;
                self.show_desktop_active = false;
                if prev_focused != Some(id) || was_desktop_focused {
                    events.push(DesktopEvent::WindowFocused(id));
                }
                return;
            }
            WmEvent::ClientClick { id, .. } => {
                self.desktop_icons_focused = false;
                self.selected_icon = None;
                self.show_desktop_active = false;
                if prev_focused != Some(id) || was_desktop_focused {
                    events.push(DesktopEvent::WindowFocused(id));
                }
                if let (Some(win), Some(app)) =
                    (self.dwm.wm.window(id), self.app_for_window(id))
                {
                    self.mouse_captured_app = Some(id);
                    events.push(DesktopEvent::ForwardToApp {
                        win_id: id,
                        app,
                        event: InputEvent::MouseButton { buttons, x, y },
                        client_rect: win.client_rect(),
                    });
                }
                return;
            }
            WmEvent::None => {}
            _ => return,
        }

        // 7. Empty Desktop & Desktop Icons (outside windows and taskbar)
        if right_pressed {
            self.context_menu.open_at(x, y);
            return;
        }

        if left_pressed {
            if let Some(app) = self.hit_test_desktop_icon(x, y) {
                self.desktop_icons_focused = true;
                if let Some((prev_app, prev_tick)) = self.last_icon_click {
                    if prev_app == app && tick.saturating_sub(prev_tick) <= DOUBLE_CLICK_TICK_WINDOW {
                        self.last_icon_click = None;
                        self.selected_icon = Some(app);
                        events.push(DesktopEvent::LaunchApp(app));
                        return;
                    }
                }
                self.selected_icon = Some(app);
                self.last_icon_click = Some((app, tick));
            } else {
                self.selected_icon = None;
                self.last_icon_click = None;
                self.desktop_icons_focused = false;
            }
        }
    }

    fn handle_mouse_scroll(
        &mut self,
        delta_y: i32,
        x: i32,
        y: i32,
        events: &mut Vec<DesktopEvent>,
    ) {
        if self.start_menu.is_open() || self.calendar.is_open() || self.context_menu.is_open() {
            return;
        }
        if let WindowHit::Client(id) = self.dwm.wm.hit_test(x, y) {
            if let (Some(win), Some(app)) = (self.dwm.wm.window(id), self.app_for_window(id)) {
                events.push(DesktopEvent::ForwardToApp {
                    win_id: id,
                    app,
                    event: InputEvent::MouseScroll { delta_y, x, y },
                    client_rect: win.client_rect(),
                });
            }
        }
    }

    fn apply_taskbar_action(
        &mut self,
        action: TaskbarAction,
        status: &DesktopStatusInfo,
        events: &mut Vec<DesktopEvent>,
    ) {
        match action {
            TaskbarAction::None => {}
            TaskbarAction::ToggleStartMenu => {
                if self.start_menu.is_open() {
                    self.start_menu.close();
                } else {
                    self.open_start_menu(status.ime_hangul);
                }
            }
            TaskbarAction::ClickApp { app, primary_win } => match primary_win {
                None => {
                    events.push(DesktopEvent::LaunchApp(app));
                }
                Some(win_id) => {
                    let is_focused_and_visible = self.dwm.wm.focused_id() == Some(win_id)
                        && !self.desktop_icons_focused
                        && self
                            .dwm
                            .wm
                            .window(win_id)
                            .is_some_and(|w| w.is_visible_on_desktop());
                    if is_focused_and_visible {
                        self.dwm.wm.minimize_window(win_id);
                    } else if self.focus_window(win_id) {
                        events.push(DesktopEvent::WindowFocused(win_id));
                    }
                }
            },
            TaskbarAction::PeekFocusWindow(win_id) => {
                if self.focus_window(win_id) {
                    events.push(DesktopEvent::WindowFocused(win_id));
                }
            }
            TaskbarAction::PeekCloseWindow(win_id) => {
                if self.close_window(win_id) {
                    events.push(DesktopEvent::WindowClosed(win_id));
                }
            }
            TaskbarAction::OpenAutoUpdate => {
                events.push(DesktopEvent::LaunchApp(DesktopAppId::AutoUpdate));
            }
            TaskbarAction::ToggleLanguage => {
                events.push(DesktopEvent::ToggleLanguage);
            }
            TaskbarAction::ToggleIme => {
                events.push(DesktopEvent::ToggleIme);
            }
            TaskbarAction::ToggleCalendar => {
                self.toggle_calendar(status.time);
            }
            TaskbarAction::ToggleShowDesktop => {
                self.toggle_show_desktop();
            }
        }
    }

    fn forward_to_focused_app(&self, event: InputEvent, events: &mut Vec<DesktopEvent>) {
        if let Some(win_id) = self.dwm.wm.focused_id() {
            if let (Some(win), Some(app)) =
                (self.dwm.wm.window(win_id), self.app_for_window(win_id))
            {
                if win.is_visible_on_desktop() {
                    events.push(DesktopEvent::ForwardToApp {
                        win_id,
                        app,
                        event,
                        client_rect: win.client_rect(),
                    });
                }
            }
        }
    }

    fn hit_test_desktop_icon(&self, x: i32, y: i32) -> Option<DesktopAppId> {
        let (_, sh) = self.dwm.wm.screen_size();
        let work_h = sh.saturating_sub(TASKBAR_HEIGHT);
        DesktopAppId::ALL
            .iter()
            .copied()
            .find(|&app| desktop_icon_rect_for(app, work_h).contains(x, y))
    }

    fn render_desktop_icons(
        &self,
        canvas: &mut Canvas<'_>,
        font: &FontRenderer<'_>,
        lang: Language,
    ) {
        let work_h = canvas.height().saturating_sub(TASKBAR_HEIGHT);

        for &app in &DesktopAppId::ALL {
            let tile = desktop_icon_rect_for(app, work_h);
            let selected = self.selected_icon == Some(app);
            let hovered = self.hover_icon == Some(app);

            if selected {
                canvas.fill_rounded_gradient_v(tile, 5, 0x7488_D0FF, 0x642C_88DC);
                canvas.stroke_rounded_rect(tile, 5, 0xD0B8_E6FF);
                let inner = tile.inset(1, 1);
                if !inner.is_empty() {
                    canvas.stroke_rounded_rect(inner, 4, 0x60FF_FFFF);
                }
            } else if hovered {
                canvas.fill_rounded_gradient_v(tile, 5, 0x42FF_FFFF, 0x3474_B8F0);
                canvas.stroke_rounded_rect(tile, 5, 0x80D8_EEFF);
            }

            // Crisp 32x32 procedural Aero icon centered near top of tile
            let icon_rect = Rect::new(tile.x + (tile.w as i32 - 32) / 2, tile.y + 8, 32, 32);
            draw_app_icon(canvas, app, icon_rect);

            // Crisp localized label with subtle dark drop-shadow for readability over Aurora wallpaper
            let label = app.name(lang);
            let (lw, _) = font.measure_str(12, label);
            let tx = tile.x + ((tile.w as i32 - lw as i32) / 2).max(2);
            let ty = icon_rect.bottom() + 7;
            let text_clip = Rect::new(tile.x + 2, ty - 2, tile.w.saturating_sub(4), 26);
            canvas.draw_text_clipped(font, 12, text_clip, tx + 1, ty + 1, label, 0xC804_0C18);
            canvas.draw_text_clipped(
                font,
                12,
                text_clip,
                tx,
                ty,
                label,
                if selected { 0xFFFF_FFFF } else { 0xF8F4_FAFF },
            );
        }
    }
}

/// Computes the left-column (auto-wrapping) desktop icon tile rectangle for `app`.
fn desktop_icon_rect_for(app: DesktopAppId, work_h: u32) -> Rect {
    let idx = DesktopAppId::ALL
        .iter()
        .position(|&a| a == app)
        .unwrap_or(0) as u32;
    let tile_w = 82u32;
    let tile_h = 74u32;
    let step_y = 84u32;
    let step_x = 92u32;
    let margin_x = 16i32;
    let margin_y = 16i32;

    let max_rows = ((work_h.saturating_sub(24)) / step_y).max(1);
    let col = idx / max_rows;
    let row = idx % max_rows;
    Rect::new(
        margin_x + (col * step_x) as i32,
        margin_y + (row * step_y) as i32,
        tile_w,
        tile_h,
    )
}
