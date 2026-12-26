//! Windows Vista / Windows 7 AeroDWM Window Manager:
//! Z-order & focus management, dragging, edge/corner resizing, Aero Snap with translucent glass preview,
//! caption button interactions, dirty-rectangle `DamageTracker`, and `AeroDwm` compositor facade.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use astralis_abi::{AeroThemeColor, DirtyRect, MouseButtons};
use astralis_font::FontRenderer;

use crate::canvas::{Canvas, Rect};
use crate::glass::{draw_aero_glass_panel_ex, AeroGlassOptions, AeroPalette};
use crate::wallpaper::render_aurora_wallpaper;
pub use crate::widgets::{
    draw_aero_window, window_caption_rects, window_client_rect, window_titlebar_rect,
    CaptionButton, CaptionButtonRects, AERO_BORDER_WIDTH, AERO_CORNER_RADIUS,
    AERO_TITLEBAR_HEIGHT,
};

/// Extra margin around window bounds invalidated to cover outer drop shadows and glow halos.
const SHADOW_DIRTY_PAD: i32 = 10;
/// Pointer proximity threshold (in pixels) to trigger Aero Snap along left/right/top screen edges.
pub const AERO_SNAP_EDGE_THRESHOLD: i32 = 12;
/// Resize grip thickness along normal window borders (in pixels).
const RESIZE_BORDER_PX: i32 = 6;
/// Resize corner grip length (in pixels).
const RESIZE_CORNER_PX: i32 = 14;
/// Maximum tracked dirty rectangles before coalescing into a single union.
const MAX_DIRTY_RECTS: usize = 16;

// ============================================================================
// Core Window Manager Types
// ============================================================================

/// Unique stable identifier for a managed Aero window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub u32);

/// Window layout/presentation state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowState {
    #[default]
    Normal,
    Minimized,
    Maximized,
    SnappedLeft,
    SnappedRight,
}

/// Interactive resize border or corner edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeEdge {
    #[default]
    None,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Aero Snap dock target while dragging near screen edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnapTarget {
    #[default]
    None,
    Left,
    Right,
    Maximize,
}

/// Result of hit-testing a screen coordinate `(x, y)` against the Z-ordered window stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowHit {
    #[default]
    None,
    CaptionButton(WindowId, CaptionButton),
    TitleBar(WindowId),
    Resize(WindowId, ResizeEdge),
    Client(WindowId),
}

/// High-level event emitted by [`WindowManager`] in response to mouse input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WmEvent {
    #[default]
    None,
    Focused(WindowId),
    Closed(WindowId),
    Minimized(WindowId),
    Maximized(WindowId),
    Restored(WindowId),
    Snapped(WindowId, SnapTarget),
    Moved(WindowId, Rect),
    Resized(WindowId, Rect),
    ClientClick {
        id: WindowId,
        local_x: i32,
        local_y: i32,
        right_button: bool,
    },
}

/// Managed Aero desktop window state and geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub id: WindowId,
    pub app_id: String,
    pub title: String,
    pub rect: Rect,
    pub restore_rect: Rect,
    pub min_size: (u32, u32),
    pub state: WindowState,
    pub resizable: bool,
    pub closable: bool,
    pub visible: bool,
    pub hover_btn: CaptionButton,
}

impl Window {
    /// Returns `true` if this window fills the desktop work area (`Maximized`).
    #[inline]
    pub const fn is_maximized(&self) -> bool {
        matches!(self.state, WindowState::Maximized)
    }

    /// Returns `true` if this window should currently be drawn and hit-tested on the desktop.
    #[inline]
    pub const fn is_visible_on_desktop(&self) -> bool {
        self.visible && !matches!(self.state, WindowState::Minimized)
    }

    /// Computes the inner client content rectangle in screen coordinates.
    #[inline]
    pub const fn client_rect(&self) -> Rect {
        window_client_rect(self.rect, self.is_maximized())
    }

    /// Computes the titlebar rectangle in screen coordinates.
    #[inline]
    pub const fn titlebar_rect(&self) -> Rect {
        window_titlebar_rect(self.rect, self.is_maximized())
    }

    /// Computes the top-right caption button rectangles in screen coordinates.
    #[inline]
    pub const fn caption_rects(&self) -> CaptionButtonRects {
        window_caption_rects(self.rect, self.is_maximized())
    }

    /// Converts screen coordinates `(x, y)` into coordinates relative to `self.client_rect()`.
    #[inline]
    pub const fn screen_to_client(&self, x: i32, y: i32) -> (i32, i32) {
        let c = self.client_rect();
        (x.saturating_sub(c.x), y.saturating_sub(c.y))
    }
}

// ============================================================================
// DamageTracker (Dirty-Rectangle Coalescing Engine)
// ============================================================================

/// Dirty-rectangle damage tracker for partial-screen presentation over `DisplayAdapter::present_rect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamageTracker {
    screen_bounds: Rect,
    rects: Vec<Rect>,
    full_dirty: bool,
}

impl DamageTracker {
    /// Creates a new damage tracker covering `(0, 0, width, height)` initially marked full-dirty.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            screen_bounds: Rect::new(0, 0, width, height),
            rects: Vec::new(),
            full_dirty: width > 0 && height > 0,
        }
    }

    /// Updates screen dimensions and marks the full surface dirty.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.screen_bounds = Rect::new(0, 0, width, height);
        self.rects.clear();
        self.full_dirty = width > 0 && height > 0;
    }

    /// Current tracked screen bounds.
    #[inline]
    pub const fn screen_bounds(&self) -> Rect {
        self.screen_bounds
    }

    /// Returns `true` if any screen region needs repainting.
    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.full_dirty || !self.rects.is_empty()
    }

    /// Returns `true` if the entire screen is marked dirty.
    #[inline]
    pub const fn is_full_dirty(&self) -> bool {
        self.full_dirty
    }

    /// Marks the entire screen dirty, discarding smaller sub-rectangles.
    pub fn mark_full_dirty(&mut self) {
        if !self.screen_bounds.is_empty() {
            self.full_dirty = true;
            self.rects.clear();
        }
    }

    /// Marks `rect` dirty (clipped to screen bounds), coalescing overlapping or touching regions.
    pub fn mark_dirty(&mut self, rect: Rect) {
        if self.full_dirty || self.screen_bounds.is_empty() {
            return;
        }
        let mut r = rect.intersect(self.screen_bounds);
        if r.is_empty() {
            return;
        }
        let screen_area = self.screen_bounds.area();
        if screen_area > 0 && r.area() * 4 >= screen_area * 3 {
            self.mark_full_dirty();
            return;
        }

        // Coalesce with any overlapping or touching existing dirty rectangles.
        loop {
            let expanded = r.outset(1, 1);
            let mut merged_idx = None;
            for (idx, existing) in self.rects.iter().enumerate() {
                if expanded.intersects(*existing) {
                    merged_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = merged_idx {
                let other = self.rects.swap_remove(idx);
                r = r.union(other).intersect(self.screen_bounds);
            } else {
                break;
            }
        }

        self.rects.push(r);

        // Bound rectangle count so presentation overhead remains tiny.
        if self.rects.len() > MAX_DIRTY_RECTS {
            let mut total = Rect::EMPTY;
            for item in self.rects.drain(..) {
                total = total.union(item);
            }
            let total = total.intersect(self.screen_bounds);
            if !total.is_empty() {
                if screen_area > 0 && total.area() * 4 >= screen_area * 3 {
                    self.full_dirty = true;
                } else {
                    self.rects.push(total);
                }
            }
        }
    }

    /// Drains and returns the list of damaged rectangles, resetting dirty state.
    pub fn take_dirty(&mut self) -> Vec<Rect> {
        if self.full_dirty {
            self.full_dirty = false;
            self.rects.clear();
            if self.screen_bounds.is_empty() {
                Vec::new()
            } else {
                vec![self.screen_bounds]
            }
        } else {
            core::mem::take(&mut self.rects)
        }
    }

    /// Drains damaged rectangles directly as [`astralis_abi::DirtyRect`] values for GPU presentation.
    pub fn take_dirty_abi(&mut self) -> Vec<DirtyRect> {
        let w = self.screen_bounds.w;
        let h = self.screen_bounds.h;
        self.take_dirty()
            .into_iter()
            .filter_map(|r| r.to_dirty_rect(w, h))
            .collect()
    }

    /// Clears all pending dirty regions without returning them.
    pub fn clear(&mut self) {
        self.full_dirty = false;
        self.rects.clear();
    }
}

// ============================================================================
// WindowManager
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveOp {
    None,
    Drag {
        id: WindowId,
        grab_x: i32,
        grab_y: i32,
        /// `true` if drag started on a maximized/snapped window and hasn't unsnapped yet.
        unsnap_on_move: bool,
    },
    Resize {
        id: WindowId,
        edge: ResizeEdge,
        start_x: i32,
        start_y: i32,
        orig_rect: Rect,
    },
    CaptionPress {
        id: WindowId,
        btn: CaptionButton,
    },
}

/// Complete Windows Vista/7 Aero Window Manager with Z-order, focus, dragging, resizing,
/// Aero Snap previews, caption actions, and dirty-rectangle tracking.
pub struct WindowManager {
    screen_w: u32,
    screen_h: u32,
    taskbar_height: u32,
    windows: Vec<Window>,
    focused: Option<WindowId>,
    next_id: u32,
    active_op: ActiveOp,
    snap_preview: SnapTarget,
    last_buttons: MouseButtons,
    damage: DamageTracker,
}

impl WindowManager {
    /// Creates a new window manager for a display of size `screen_w x screen_h`
    /// with a reserved bottom taskbar of `taskbar_height` pixels (typically 40).
    pub fn new(screen_w: u32, screen_h: u32, taskbar_height: u32) -> Self {
        Self {
            screen_w,
            screen_h,
            taskbar_height,
            windows: Vec::new(),
            focused: None,
            next_id: 1,
            active_op: ActiveOp::None,
            snap_preview: SnapTarget::None,
            last_buttons: MouseButtons::default(),
            damage: DamageTracker::new(screen_w, screen_h),
        }
    }

    /// Returns screen width and height.
    #[inline]
    pub const fn screen_size(&self) -> (u32, u32) {
        (self.screen_w, self.screen_h)
    }

    /// Returns the reserved taskbar height in pixels.
    #[inline]
    pub const fn taskbar_height(&self) -> u32 {
        self.taskbar_height
    }

    /// Returns the usable desktop work area excluding the taskbar.
    #[inline]
    pub const fn work_area(&self) -> Rect {
        Rect::new(
            0,
            0,
            self.screen_w,
            self.screen_h.saturating_sub(self.taskbar_height),
        )
    }

    /// Updates screen dimensions and re-fits maximized/snapped windows cleanly.
    pub fn resize_screen(&mut self, screen_w: u32, screen_h: u32) {
        self.screen_w = screen_w;
        self.screen_h = screen_h;
        let work = self.work_area();
        for w in &mut self.windows {
            match w.state {
                WindowState::Maximized => w.rect = work,
                WindowState::SnappedLeft => w.rect = snap_rect_for(work, SnapTarget::Left),
                WindowState::SnappedRight => w.rect = snap_rect_for(work, SnapTarget::Right),
                WindowState::Normal | WindowState::Minimized => {
                    // Keep titlebar reachable inside the new work area.
                    let max_x = (work.w as i32 - 80).max(0);
                    let max_y = (work.h as i32 - AERO_TITLEBAR_HEIGHT as i32).max(0);
                    w.rect.x = w.rect.x.clamp(0, max_x);
                    w.rect.y = w.rect.y.clamp(0, max_y);
                }
            }
        }
        self.damage.resize(screen_w, screen_h);
    }

    /// Creates a new visible window, places it on top of the Z-order, focuses it, and marks it dirty.
    pub fn create_window(
        &mut self,
        app_id: impl Into<String>,
        title: impl Into<String>,
        rect: Rect,
    ) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);

        // Invalidate previously focused window so its inactive chrome repaints.
        if let Some(prev_id) = self.focused {
            if let Some(prev_rect) = self.window(prev_id).map(|w| w.rect) {
                self.damage.mark_dirty(prev_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
            }
        }

        let win = Window {
            id,
            app_id: app_id.into(),
            title: title.into(),
            rect,
            restore_rect: rect,
            min_size: (240, 160),
            state: WindowState::Normal,
            resizable: true,
            closable: true,
            visible: true,
            hover_btn: CaptionButton::None,
        };
        self.damage.mark_dirty(win.rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        self.windows.push(win);
        self.focused = Some(id);
        id
    }

    /// Closes and removes window `id`, updating focus to the next topmost visible window.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        let pos = match self.windows.iter().position(|w| w.id == id) {
            Some(p) => p,
            None => return false,
        };
        let removed = self.windows.remove(pos);
        self.damage
            .mark_dirty(removed.rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        if matches!(
            self.active_op,
            ActiveOp::Drag { id: op_id, .. }
                | ActiveOp::Resize { id: op_id, .. }
                | ActiveOp::CaptionPress { id: op_id, .. }
                if op_id == id
        ) {
            self.clear_snap_preview();
            self.active_op = ActiveOp::None;
        }
        if self.focused == Some(id) {
            self.focus_topmost_visible();
        }
        true
    }

    /// Raises `id` to the top of the Z-order, restores it if minimized, and gives it input focus.
    pub fn focus_window(&mut self, id: WindowId) -> bool {
        let pos = match self.windows.iter().position(|w| w.id == id) {
            Some(p) => p,
            None => return false,
        };
        if let Some(prev_id) = self.focused {
            if prev_id != id {
                if let Some(prev_rect) = self.window(prev_id).map(|w| w.rect) {
                    self.damage
                        .mark_dirty(prev_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
                }
            }
        }
        let mut win = self.windows.remove(pos);
        if win.state == WindowState::Minimized {
            win.state = WindowState::Normal;
            win.rect = win.restore_rect;
        }
        win.visible = true;
        self.damage
            .mark_dirty(win.rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        self.windows.push(win);
        self.focused = Some(id);
        true
    }

    /// Minimizes window `id` to the taskbar and shifts focus to the next topmost visible window.
    pub fn minimize_window(&mut self, id: WindowId) -> bool {
        let win = match self.windows.iter_mut().find(|w| w.id == id) {
            Some(w) => w,
            None => return false,
        };
        if win.state == WindowState::Normal {
            win.restore_rect = win.rect;
        }
        let dirty_rect = win.rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD);
        win.state = WindowState::Minimized;
        win.hover_btn = CaptionButton::None;
        self.damage.mark_dirty(dirty_rect);
        if self.focused == Some(id) {
            self.focus_topmost_visible();
        }
        true
    }

    /// Toggles window `id` between `Maximized` and `Normal`.
    pub fn toggle_maximize(&mut self, id: WindowId) -> bool {
        let work = self.work_area();
        let win = match self.windows.iter_mut().find(|w| w.id == id) {
            Some(w) => w,
            None => return false,
        };
        let old_rect = win.rect;
        match win.state {
            WindowState::Maximized => {
                win.state = WindowState::Normal;
                win.rect = win.restore_rect;
            }
            _ => {
                if win.state == WindowState::Normal {
                    win.restore_rect = win.rect;
                }
                win.state = WindowState::Maximized;
                win.rect = work;
            }
        }
        let new_rect = win.rect;
        self.damage.mark_dirty(old_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        self.damage.mark_dirty(new_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        true
    }

    /// Restores a minimized, maximized, or snapped window back to `Normal` at `restore_rect`.
    pub fn restore_window(&mut self, id: WindowId) -> bool {
        let win = match self.windows.iter_mut().find(|w| w.id == id) {
            Some(w) => w,
            None => return false,
        };
        let old_rect = win.rect;
        win.state = WindowState::Normal;
        win.rect = win.restore_rect;
        win.visible = true;
        let new_rect = win.rect;
        self.damage.mark_dirty(old_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        self.damage.mark_dirty(new_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        true
    }

    /// Applies an Aero Snap dock (`Left`, `Right`, or `Maximize`) to window `id`.
    pub fn snap_window(&mut self, id: WindowId, target: SnapTarget) -> bool {
        if target == SnapTarget::None {
            return false;
        }
        let work = self.work_area();
        let win = match self.windows.iter_mut().find(|w| w.id == id) {
            Some(w) => w,
            None => return false,
        };
        let old_rect = win.rect;
        if win.state == WindowState::Normal {
            win.restore_rect = win.rect;
        }
        win.rect = snap_rect_for(work, target);
        win.state = match target {
            SnapTarget::Left => WindowState::SnappedLeft,
            SnapTarget::Right => WindowState::SnappedRight,
            SnapTarget::Maximize => WindowState::Maximized,
            SnapTarget::None => WindowState::Normal,
        };
        let new_rect = win.rect;
        self.damage.mark_dirty(old_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        self.damage.mark_dirty(new_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        true
    }

    /// Updates a window's title text and invalidates its titlebar.
    pub fn set_title(&mut self, id: WindowId, title: impl Into<String>) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
            w.title = title.into();
            let tb = w.titlebar_rect();
            self.damage.mark_dirty(tb);
        }
    }

    /// Marks window `id`'s area (including drop shadow) dirty.
    pub fn mark_window_dirty(&mut self, id: WindowId) {
        if let Some(r) = self.window(id).map(|w| w.rect) {
            self.damage.mark_dirty(r.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
        }
    }

    /// Looks up a window by ID.
    #[inline]
    pub fn window(&self, id: WindowId) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// Mutably looks up a window by ID.
    #[inline]
    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    /// Returns all windows ordered bottom-to-top (painter's Z-order).
    #[inline]
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    /// Returns the currently focused [`WindowId`], if any.
    #[inline]
    pub const fn focused_id(&self) -> Option<WindowId> {
        self.focused
    }

    /// Returns `true` if a window drag or resize gesture is actively in progress.
    #[inline]
    pub const fn is_dragging_or_resizing(&self) -> bool {
        matches!(self.active_op, ActiveOp::Drag { .. } | ActiveOp::Resize { .. })
    }

    /// Returns the active Aero Snap preview target while dragging near a screen edge.
    #[inline]
    pub const fn snap_preview_target(&self) -> SnapTarget {
        self.snap_preview
    }

    /// Returns the screen rectangle for the active Aero Snap translucent preview outline, if any.
    pub fn snap_preview_rect(&self) -> Option<Rect> {
        if self.snap_preview == SnapTarget::None {
            None
        } else {
            Some(snap_rect_for(self.work_area(), self.snap_preview))
        }
    }

    /// Renders the authentic Windows 7 Aero Snap translucent glass outline preview if active.
    pub fn draw_snap_preview(&self, canvas: &mut Canvas<'_>, theme: AeroThemeColor) {
        if let Some(r) = self.snap_preview_rect() {
            let preview = r.inset(4, 4);
            if preview.is_empty() {
                return;
            }
            let palette = AeroPalette::from_theme(theme);
            let opts = AeroGlassOptions {
                theme,
                blur_radius: 4,
                opacity: 96,
                r_tl: 6,
                r_tr: 6,
                r_br: 6,
                r_bl: 6,
                focused: true,
                draw_shadow: false,
                draw_reflections: true,
                draw_borders: false,
                custom_tint: Some(palette.snap_fill),
            };
            draw_aero_glass_panel_ex(canvas, preview, opts);
            canvas.stroke_rounded_rect(preview.inset(1, 1), 5, 0xCCFF_FFFF);
            canvas.stroke_rounded_rect(preview, 6, palette.snap_border);
        }
    }

    /// Accesses the internal [`DamageTracker`].
    #[inline]
    pub const fn damage(&self) -> &DamageTracker {
        &self.damage
    }

    /// Mutably accesses the internal [`DamageTracker`].
    #[inline]
    pub fn damage_mut(&mut self) -> &mut DamageTracker {
        &mut self.damage
    }

    /// Hit-tests screen coordinate `(x, y)` from topmost visible window down to bottommost.
    pub fn hit_test(&self, x: i32, y: i32) -> WindowHit {
        for win in self.windows.iter().rev() {
            if !win.is_visible_on_desktop() || !win.rect.contains(x, y) {
                continue;
            }
            // 1. Caption buttons always take priority inside the top-right cluster.
            let btn = win.caption_rects().hit_test(x, y);
            if btn != CaptionButton::None {
                return WindowHit::CaptionButton(win.id, btn);
            }
            // 2. Resize edges/corners on normal resizable windows.
            if win.resizable && win.state == WindowState::Normal {
                let edge = hit_test_resize_edge(win.rect, x, y);
                if edge != ResizeEdge::None {
                    return WindowHit::Resize(win.id, edge);
                }
            }
            // 3. Titlebar drag area.
            if win.titlebar_rect().contains(x, y) {
                return WindowHit::TitleBar(win.id);
            }
            // 4. Client area.
            return WindowHit::Client(win.id);
        }
        WindowHit::None
    }

    /// Processes pointer motion `(x, y)` for caption hover glow, dragging, Aero Snap, and resizing.
    pub fn on_mouse_move(&mut self, x: i32, y: i32) -> WmEvent {
        match self.active_op {
            ActiveOp::Drag {
                id,
                mut grab_x,
                mut grab_y,
                unsnap_on_move,
            } => {
                let work = self.work_area();
                if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
                    let old_rect = win.rect;
                    if unsnap_on_move {
                        // Restore normal window dimensions centered horizontally under cursor!
                        let restore_w = win.restore_rect.w.max(win.min_size.0);
                        let restore_h = win.restore_rect.h.max(win.min_size.1);
                        grab_x = (restore_w as i32 / 2).clamp(24, (restore_w as i32) - 24);
                        grab_y = grab_y.clamp(4, AERO_TITLEBAR_HEIGHT as i32 - 4);
                        win.rect.w = restore_w;
                        win.rect.h = restore_h;
                        win.state = WindowState::Normal;
                        self.active_op = ActiveOp::Drag {
                            id,
                            grab_x,
                            grab_y,
                            unsnap_on_move: false,
                        };
                    }
                    let new_x = x.saturating_sub(grab_x);
                    let max_y = (work.bottom() - AERO_TITLEBAR_HEIGHT as i32).max(0);
                    let new_y = y.saturating_sub(grab_y).clamp(0, max_y);
                    win.rect.x = new_x;
                    win.rect.y = new_y;
                    let new_rect = win.rect;

                    self.damage.mark_dirty(old_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
                    self.damage.mark_dirty(new_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));

                    // Detect Aero Snap edge proximity while dragging.
                    let new_snap = detect_snap_target(x, y, self.screen_w);
                    self.set_snap_preview(new_snap);

                    return WmEvent::Moved(id, new_rect);
                }
            }
            ActiveOp::Resize {
                id,
                edge,
                start_x,
                start_y,
                orig_rect,
            } => {
                let work = self.work_area();
                if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
                    let old_rect = win.rect;
                    let dx = x.saturating_sub(start_x);
                    let dy = y.saturating_sub(start_y);
                    let resized = apply_resize(orig_rect, edge, dx, dy, win.min_size, work);
                    win.rect = resized;
                    win.restore_rect = resized;
                    self.damage.mark_dirty(old_rect.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
                    self.damage.mark_dirty(resized.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
                    return WmEvent::Resized(id, resized);
                }
            }
            ActiveOp::CaptionPress { id, .. } => {
                // Keep hover highlight live while pointer drags across caption buttons.
                let hit = self.hit_test(x, y);
                let hovered = match hit {
                    WindowHit::CaptionButton(hid, btn) if hid == id => btn,
                    _ => CaptionButton::None,
                };
                self.update_caption_hover(Some((id, hovered)));
            }
            ActiveOp::None => {
                let hit = self.hit_test(x, y);
                let target = match hit {
                    WindowHit::CaptionButton(id, btn) => Some((id, btn)),
                    _ => None,
                };
                self.update_caption_hover(target);
            }
        }
        WmEvent::None
    }

    /// Processes a mouse button press at `(x, y)`.
    pub fn on_mouse_down(&mut self, x: i32, y: i32, left: bool, right: bool) -> WmEvent {
        let hit = self.hit_test(x, y);
        match hit {
            WindowHit::None => WmEvent::None,
            WindowHit::CaptionButton(id, btn) => {
                self.focus_window(id);
                if left {
                    self.active_op = ActiveOp::CaptionPress { id, btn };
                    self.update_caption_hover(Some((id, btn)));
                }
                WmEvent::Focused(id)
            }
            WindowHit::TitleBar(id) => {
                self.focus_window(id);
                if left {
                    if let Some(win) = self.window(id) {
                        let grab_x = x.saturating_sub(win.rect.x);
                        let grab_y = y.saturating_sub(win.rect.y);
                        let unsnap_on_move = win.state != WindowState::Normal;
                        self.active_op = ActiveOp::Drag {
                            id,
                            grab_x,
                            grab_y,
                            unsnap_on_move,
                        };
                    }
                }
                WmEvent::Focused(id)
            }
            WindowHit::Resize(id, edge) => {
                self.focus_window(id);
                if left {
                    if let Some(win) = self.window(id) {
                        self.active_op = ActiveOp::Resize {
                            id,
                            edge,
                            start_x: x,
                            start_y: y,
                            orig_rect: win.rect,
                        };
                    }
                }
                WmEvent::Focused(id)
            }
            WindowHit::Client(id) => {
                self.focus_window(id);
                if let Some(win) = self.window(id) {
                    let (local_x, local_y) = win.screen_to_client(x, y);
                    return WmEvent::ClientClick {
                        id,
                        local_x,
                        local_y,
                        right_button: right && !left,
                    };
                }
                WmEvent::Focused(id)
            }
        }
    }

    /// Processes a mouse button release at `(x, y)` (completing Aero Snap or caption button click).
    pub fn on_mouse_up(&mut self, x: i32, y: i32, left_released: bool) -> WmEvent {
        if !left_released {
            return WmEvent::None;
        }
        let op = self.active_op;
        self.active_op = ActiveOp::None;

        match op {
            ActiveOp::Drag { id, .. } => {
                let target = self.snap_preview;
                self.clear_snap_preview();
                if target != SnapTarget::None {
                    if self.snap_window(id, target) {
                        return WmEvent::Snapped(id, target);
                    }
                } else if let Some(win) = self.window_mut(id) {
                    if win.state == WindowState::Normal {
                        win.restore_rect = win.rect;
                    }
                }
                WmEvent::None
            }
            ActiveOp::Resize { .. } => WmEvent::None,
            ActiveOp::CaptionPress { id, btn } => {
                // Execute caption button only if released over the same button.
                let hit = self.hit_test(x, y);
                if hit == WindowHit::CaptionButton(id, btn) {
                    match btn {
                        CaptionButton::Close => {
                            let closable = self.window(id).map(|w| w.closable).unwrap_or(false);
                            if closable && self.close_window(id) {
                                return WmEvent::Closed(id);
                            }
                        }
                        CaptionButton::Minimize => {
                            if self.minimize_window(id) {
                                return WmEvent::Minimized(id);
                            }
                        }
                        CaptionButton::Maximize => {
                            let was_max = self
                                .window(id)
                                .map(|w| w.state == WindowState::Maximized)
                                .unwrap_or(false);
                            if self.toggle_maximize(id) {
                                return if was_max {
                                    WmEvent::Restored(id)
                                } else {
                                    WmEvent::Maximized(id)
                                };
                            }
                        }
                        CaptionButton::None => {}
                    }
                }
                WmEvent::None
            }
            ActiveOp::None => WmEvent::None,
        }
    }

    /// Convenience adapter for [`astralis_abi::InputEvent::MouseButton`] button state transitions.
    pub fn handle_mouse_buttons(&mut self, buttons: MouseButtons, x: i32, y: i32) -> WmEvent {
        let prev = self.last_buttons;
        self.last_buttons = buttons;

        let left_pressed = buttons.left && !prev.left;
        let right_pressed = buttons.right && !prev.right;
        let left_released = !buttons.left && prev.left;

        if left_pressed || right_pressed {
            self.on_mouse_down(x, y, left_pressed, right_pressed)
        } else if left_released {
            self.on_mouse_up(x, y, true)
        } else {
            WmEvent::None
        }
    }

    fn focus_topmost_visible(&mut self) {
        self.focused = self
            .windows
            .iter()
            .rev()
            .find(|w| w.is_visible_on_desktop())
            .map(|w| w.id);
        if let Some(new_id) = self.focused {
            if let Some(r) = self.window(new_id).map(|w| w.rect) {
                self.damage.mark_dirty(r.outset(SHADOW_DIRTY_PAD, SHADOW_DIRTY_PAD));
            }
        }
    }

    fn update_caption_hover(&mut self, target: Option<(WindowId, CaptionButton)>) {
        for win in &mut self.windows {
            let desired = match target {
                Some((id, btn)) if win.id == id => btn,
                _ => CaptionButton::None,
            };
            if win.hover_btn != desired {
                win.hover_btn = desired;
                let cluster = win.caption_rects().cluster().outset(4, 4);
                self.damage.mark_dirty(cluster);
            }
        }
    }

    fn set_snap_preview(&mut self, target: SnapTarget) {
        if self.snap_preview == target {
            return;
        }
        if let Some(old_r) = self.snap_preview_rect() {
            self.damage.mark_dirty(old_r);
        }
        self.snap_preview = target;
        if let Some(new_r) = self.snap_preview_rect() {
            self.damage.mark_dirty(new_r);
        }
    }

    fn clear_snap_preview(&mut self) {
        self.set_snap_preview(SnapTarget::None);
    }
}

/// Detects Aero Snap dock target from cursor position `(x, y)` and display width.
#[inline]
fn detect_snap_target(x: i32, y: i32, screen_w: u32) -> SnapTarget {
    if x <= AERO_SNAP_EDGE_THRESHOLD {
        SnapTarget::Left
    } else if screen_w > 0 && x >= (screen_w as i32) - AERO_SNAP_EDGE_THRESHOLD {
        SnapTarget::Right
    } else if y <= AERO_SNAP_EDGE_THRESHOLD {
        SnapTarget::Maximize
    } else {
        SnapTarget::None
    }
}

/// Computes the target dock rectangle for an Aero Snap target inside `work_area`.
#[inline]
fn snap_rect_for(work: Rect, target: SnapTarget) -> Rect {
    match target {
        SnapTarget::None => Rect::EMPTY,
        SnapTarget::Maximize => work,
        SnapTarget::Left => Rect::new(work.x, work.y, work.w / 2, work.h),
        SnapTarget::Right => {
            let half = work.w / 2;
            Rect::new(work.x + half as i32, work.y, work.w - half, work.h)
        }
    }
}

/// Hit-tests the 6px perimeter resize border and 14px corner grips of a normal window.
fn hit_test_resize_edge(rect: Rect, x: i32, y: i32) -> ResizeEdge {
    let left_dist = x - rect.x;
    let right_dist = rect.right() - 1 - x;
    let top_dist = y - rect.y;
    let bot_dist = rect.bottom() - 1 - y;

    let near_l = left_dist < RESIZE_BORDER_PX;
    let near_r = right_dist < RESIZE_BORDER_PX;
    let near_t = top_dist < RESIZE_BORDER_PX;
    let near_b = bot_dist < RESIZE_BORDER_PX;

    if !near_l && !near_r && !near_t && !near_b {
        return ResizeEdge::None;
    }

    let c_l = left_dist < RESIZE_CORNER_PX;
    let c_r = right_dist < RESIZE_CORNER_PX;
    let c_t = top_dist < RESIZE_CORNER_PX;
    let c_b = bot_dist < RESIZE_CORNER_PX;

    if c_l && c_t {
        ResizeEdge::TopLeft
    } else if c_r && c_t {
        ResizeEdge::TopRight
    } else if c_l && c_b {
        ResizeEdge::BottomLeft
    } else if c_r && c_b {
        ResizeEdge::BottomRight
    } else if near_l {
        ResizeEdge::Left
    } else if near_r {
        ResizeEdge::Right
    } else if near_t {
        ResizeEdge::Top
    } else if near_b {
        ResizeEdge::Bottom
    } else {
        ResizeEdge::None
    }
}

/// Applies a resize delta `(dx, dy)` along `edge` respecting `min_size` and desktop `work_area`.
fn apply_resize(
    orig: Rect,
    edge: ResizeEdge,
    dx: i32,
    dy: i32,
    min_size: (u32, u32),
    work: Rect,
) -> Rect {
    let mut left = orig.x;
    let mut top = orig.y;
    let mut right = orig.right();
    let mut bottom = orig.bottom();

    let min_w = min_size.0.max(120) as i32;
    let min_h = min_size.1.max(80) as i32;

    match edge {
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => {
            left = (orig.x + dx).min(right - min_w);
        }
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => {
            right = (orig.right() + dx).max(left + min_w);
        }
        _ => {}
    }

    match edge {
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => {
            top = (orig.y + dy).clamp(work.y, bottom - min_h);
        }
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => {
            let max_bottom = work.bottom().max(top + min_h);
            bottom = (orig.bottom() + dy).clamp(top + min_h, max_bottom);
        }
        _ => {}
    }

    Rect::from_ltrb(left, top, right, bottom)
}

// ============================================================================
// AeroDWM High-Level Compositor Facade
// ============================================================================

/// High-level Windows Vista / Windows 7 Aero Glass Desktop Window Manager (`AeroDWM`).
///
/// Combines [`WindowManager`], cached procedural Aurora wallpaper pixels, and Aero glass settings
/// (`theme`, `blur_radius`, `glass_opacity`) for fast dirty-rect compositing.
pub struct AeroDwm {
    pub wm: WindowManager,
    pub theme: AeroThemeColor,
    pub blur_radius: u32,
    pub glass_opacity: u8,
    wallpaper_w: u32,
    wallpaper_h: u32,
    wallpaper_buf: Vec<u32>,
}

/// Canonical alias matching the Windows AeroDWM compositor branding.
pub type AeroDWM = AeroDwm;

impl AeroDwm {
    /// Initializes `AeroDwm` at `(width, height)`, pre-rendering the procedural Aurora wallpaper.
    pub fn new(width: u32, height: u32, taskbar_height: u32, theme: AeroThemeColor) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut wallpaper_buf = vec![0xFF06_1830u32; count];
        if width > 0 && height > 0 {
            render_aurora_wallpaper(&mut wallpaper_buf, width, height, theme);
        }
        Self {
            wm: WindowManager::new(width, height, taskbar_height),
            theme,
            blur_radius: 7,
            glass_opacity: 176,
            wallpaper_w: width,
            wallpaper_h: height,
            wallpaper_buf,
        }
    }

    /// Resizes the compositor and regenerates the cached Aurora wallpaper.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.wallpaper_w = width;
        self.wallpaper_h = height;
        let count = (width as usize).saturating_mul(height as usize);
        self.wallpaper_buf.resize(count, 0xFF06_1830);
        if width > 0 && height > 0 {
            render_aurora_wallpaper(&mut self.wallpaper_buf, width, height, self.theme);
        }
        self.wm.resize_screen(width, height);
    }

    /// Switches the active Aero theme color, updates the cached Aurora wallpaper, and marks full dirty.
    pub fn set_theme(&mut self, theme: AeroThemeColor) {
        if self.theme != theme {
            self.theme = theme;
            if self.wallpaper_w > 0 && self.wallpaper_h > 0 {
                render_aurora_wallpaper(
                    &mut self.wallpaper_buf,
                    self.wallpaper_w,
                    self.wallpaper_h,
                    theme,
                );
            }
            self.wm.damage_mut().mark_full_dirty();
        }
    }

    /// Sets the frosted glass blur radius (`0..=24`) and marks full dirty.
    pub fn set_blur_radius(&mut self, radius: u32) {
        let clamped = radius.min(24);
        if self.blur_radius != clamped {
            self.blur_radius = clamped;
            self.wm.damage_mut().mark_full_dirty();
        }
    }

    /// Sets the glass tint opacity (`0..=255`) and marks full dirty.
    pub fn set_glass_opacity(&mut self, opacity: u8) {
        if self.glass_opacity != opacity {
            self.glass_opacity = opacity;
            self.wm.damage_mut().mark_full_dirty();
        }
    }

    /// Returns the cached procedural Aurora wallpaper pixel slice.
    #[inline]
    pub fn wallpaper_pixels(&self) -> &[u32] {
        &self.wallpaper_buf
    }

    /// Fast opaque blit of a dirty `rect` from the cached Aurora wallpaper onto `canvas`.
    #[inline]
    pub fn blit_wallpaper(&self, canvas: &mut Canvas<'_>, rect: Rect) {
        canvas.blit_opaque_subrect(rect, &self.wallpaper_buf, self.wallpaper_w as usize);
    }

    /// Composites a single window's authentic Aero Glass chrome onto `canvas` and returns its inner client [`Rect`].
    pub fn compose_window_frame(
        &self,
        canvas: &mut Canvas<'_>,
        win: &Window,
        font: &FontRenderer<'_>,
    ) -> Rect {
        let focused = self.wm.focused_id() == Some(win.id);
        draw_aero_window(
            canvas,
            &win.title,
            win.rect,
            focused,
            win.is_maximized(),
            win.hover_btn,
            self.theme,
            self.blur_radius,
            self.glass_opacity,
            font,
        )
    }

    /// Draws the active Aero Snap translucent preview outline on `canvas`, if dragging near an edge.
    #[inline]
    pub fn compose_snap_preview(&self, canvas: &mut Canvas<'_>) {
        self.wm.draw_snap_preview(canvas, self.theme);
    }
}
