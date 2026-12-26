//! Authentic Windows 7 Aero Logon Screen (`LoginScreen`) rendered over the Astralis Aurora wallpaper.

use alloc::string::String;
use alloc::vec::Vec;
use aero_wm::{
    draw_aero_button, draw_aero_glass_panel_ex, draw_aero_text_input, tr, AeroGlassOptions,
    AeroPalette, Canvas, Rect, TextKey,
};
use astralis_abi::{AeroThemeColor, InputEvent, KeyCode, Language, MouseButtons};
use astralis_font::FontRenderer;

use crate::icons::{draw_power_icon, draw_right_arrow, draw_user_avatar};
use crate::types::{DesktopEvent, DesktopStatusInfo};

/// Computed screen-space rectangles for every interactive control on the Aero Login Screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginLayout {
    pub card: Rect,
    pub avatar: Rect,
    pub password_box: Rect,
    pub arrow_btn: Rect,
    pub sign_in_btn: Rect,
    pub lang_btn: Rect,
    pub power_btn: Rect,
    pub power_popup: Rect,
    pub restart_item: Rect,
    pub shutdown_item: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LoginHover {
    #[default]
    None,
    Avatar,
    PasswordBox,
    ArrowBtn,
    SignInBtn,
    LangBtn,
    PowerBtn,
    RestartItem,
    ShutdownItem,
}

/// Stateful Windows 7 Aero Logon Screen controller.
#[derive(Debug, Clone)]
pub struct LoginScreen {
    logged_in: bool,
    password: String,
    password_focused: bool,
    power_menu_open: bool,
    hover: LoginHover,
    pressed: LoginHover,
    last_buttons: MouseButtons,
}

impl Default for LoginScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginScreen {
    /// Creates a new Aero Login Screen (initially locked, ready for frictionless Sign In).
    pub fn new() -> Self {
        Self {
            logged_in: false,
            password: String::new(),
            password_focused: true,
            power_menu_open: false,
            hover: LoginHover::None,
            pressed: LoginHover::None,
            last_buttons: MouseButtons::default(),
        }
    }

    /// Returns `true` once the user has signed in or login was bypassed.
    #[inline]
    pub const fn is_logged_in(&self) -> bool {
        self.logged_in
    }

    /// Bypasses the login screen directly into the Aero Desktop (ideal for Live Desktop mode).
    pub fn bypass_login(&mut self) {
        self.logged_in = true;
        self.power_menu_open = false;
        self.password.clear();
    }

    /// Returns to the login screen (Lock / Log Off).
    pub fn lock(&mut self) {
        self.logged_in = false;
        self.password.clear();
        self.password_focused = true;
        self.power_menu_open = false;
        self.hover = LoginHover::None;
        self.pressed = LoginHover::None;
    }

    /// Returns the currently entered password text (optional/empty logs right in).
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Returns `true` if the bottom-right Power popup menu is currently expanded.
    #[inline]
    pub const fn is_power_menu_open(&self) -> bool {
        self.power_menu_open
    }

    /// Computes responsive screen-space geometry for all login controls at `(screen_w, screen_h)`.
    pub fn layout(&self, screen_w: u32, screen_h: u32) -> LoginLayout {
        let sw = screen_w as i32;
        let sh = screen_h as i32;

        let card_w = 360u32.min(screen_w.saturating_sub(32)).max(240);
        let card_h = 286u32.min(screen_h.saturating_sub(110)).max(210);
        let card_x = (sw - card_w as i32) / 2;
        let card_y = ((sh - card_h as i32) / 2).max(48);
        let card = Rect::new(card_x, card_y, card_w, card_h);

        let avatar_sz = 88u32;
        let avatar = Rect::new(
            card.x + (card.w as i32 - avatar_sz as i32) / 2,
            card.y + 22,
            avatar_sz,
            avatar_sz,
        );

        let input_row_w = card.w.saturating_sub(56).min(276);
        let input_row_x = card.x + (card.w as i32 - input_row_w as i32) / 2;
        let input_row_y = avatar.bottom() + 48;
        let arrow_w = 34u32;
        let gap = 6u32;
        let pw_w = input_row_w.saturating_sub(arrow_w + gap);

        let password_box = Rect::new(input_row_x, input_row_y, pw_w, 30);
        let arrow_btn = Rect::new(
            password_box.right() + gap as i32,
            input_row_y,
            arrow_w,
            30,
        );

        let sign_w = 156u32.min(input_row_w);
        let sign_in_btn = Rect::new(
            card.x + (card.w as i32 - sign_w as i32) / 2,
            password_box.bottom() + 14,
            sign_w,
            32,
        );

        // Bottom-left Language pill
        let lang_btn = Rect::new(22, (sh - 52).max(8), 124, 32);

        // Bottom-right glossy Power button & popup above it
        let power_btn = Rect::new((sw - 122).max(160), (sh - 52).max(8), 100, 32);
        let popup_w = 156u32;
        let popup_h = 74u32;
        let power_popup = Rect::new(
            (power_btn.right() - popup_w as i32).max(8),
            (power_btn.y - popup_h as i32 - 8).max(8),
            popup_w,
            popup_h,
        );
        let restart_item = Rect::new(
            power_popup.x + 6,
            power_popup.y + 6,
            popup_popup_inner_w(power_popup),
            28,
        );
        let shutdown_item = Rect::new(
            power_popup.x + 6,
            power_popup.y + 38,
            popup_popup_inner_w(power_popup),
            28,
        );

        LoginLayout {
            card,
            avatar,
            password_box,
            arrow_btn,
            sign_in_btn,
            lang_btn,
            power_btn,
            power_popup,
            restart_item,
            shutdown_item,
        }
    }

    /// Renders the complete Windows 7 Aero Logon Screen over the Aurora wallpaper on `canvas`.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        canvas: &mut Canvas<'_>,
        font: &FontRenderer<'_>,
        status: &DesktopStatusInfo,
        theme: AeroThemeColor,
        blur_radius: u32,
        opacity: u8,
        tick: u64,
    ) {
        let w = canvas.width();
        let h = canvas.height();
        if w == 0 || h == 0 {
            return;
        }
        let palette = AeroPalette::from_theme(theme);
        let lay = self.layout(w, h);
        let lang = status.language;

        // Subtle dark atmospheric top/bottom glass bands framing the Aurora wallpaper
        canvas.fill_gradient_v(Rect::new(0, 0, w, 64), 0x6004_0C18, 0x0004_0C18);
        canvas.fill_gradient_v(
            Rect::new(0, (h as i32 - 76).max(0), w, 76),
            0x0004_0C18,
            0x7804_0C18,
        );

        // Top subtle branding: "Astralis OS 1.0 Aero"
        let brand = "Astralis OS 1.0 Aero";
        let (bw, _) = font.measure_str(18, brand);
        let bx = (w as i32 - bw as i32) / 2;
        canvas.draw_text_glow(font, 18, bx, 18, brand, 0xF4FF_FFFF, 0x7024_8CE0);

        // Subtle top-right firmware & slot indicator pill
        let fw_text = if status.is_live_mode {
            "LIVE"
        } else {
            status.firmware.as_str()
        };
        let (fw_w, fw_h) = font.measure_str(12, fw_text);
        let pill_w = fw_w + 18;
        let pill = Rect::new((w as i32 - pill_w as i32 - 20).max(8), 16, pill_w, 22);
        canvas.fill_rounded_rect(pill, 11, 0x560C_1E32);
        canvas.stroke_rounded_rect(pill, 11, 0x68FF_FFFF);
        canvas.draw_text_clipped(
            font,
            12,
            pill,
            pill.x + ((pill.w as i32 - fw_w as i32) / 2),
            pill.y + ((pill.h as i32 - fw_h as i32) / 2),
            fw_text,
            0xE8E8_F6FF,
        );

        // Centered translucent Aero glass user tile
        let card_opts = AeroGlassOptions {
            theme,
            blur_radius,
            opacity: opacity.min(195),
            r_tl: 12,
            r_tr: 12,
            r_br: 12,
            r_bl: 12,
            focused: true,
            draw_shadow: true,
            draw_reflections: true,
            draw_borders: true,
            custom_tint: Some(palette.taskbar_tint),
        };
        draw_aero_glass_panel_ex(canvas, lay.card, card_opts);

        // Glowing avatar ring & Windows 7 glass user portrait
        let avatar_hovered = self.hover == LoginHover::Avatar;
        draw_user_avatar(canvas, lay.avatar, theme, avatar_hovered);

        // Username & welcome subtitle
        let uname = if status.username.is_empty() {
            "user"
        } else {
            status.username.as_str()
        };
        let (uw, uh) = font.measure_str(18, uname);
        let ux = lay.card.x + (lay.card.w as i32 - uw as i32) / 2;
        let uy = lay.avatar.bottom() + 10;
        canvas.draw_text_glow(font, 18, ux, uy, uname, 0xFFFF_FFFF, 0x6010_2840);

        let welcome = tr(lang, TextKey::LoginWelcome);
        let (ww, _) = font.measure_str(12, welcome);
        let wx = lay.card.x + (lay.card.w as i32 - ww as i32) / 2;
        canvas.draw_text(font, 12, wx, uy + uh as i32 + 2, welcome, 0xCCDF_EEFF);

        // Masked password input box (optional/empty logs right in!)
        let mut masked = String::with_capacity(self.password.len());
        for _ in self.password.chars() {
            masked.push('*');
        }
        let caret_visible = self.password_focused && (tick / 25).is_multiple_of(2);
        draw_aero_text_input(
            canvas,
            lay.password_box,
            &masked,
            None,
            tr(lang, TextKey::LoginEnterPassword),
            self.password_focused,
            caret_visible,
            font,
        );

        // Glossy sky-blue arrow submit button (`→`) right next to password box
        draw_glossy_blue_arrow_button(
            canvas,
            lay.arrow_btn,
            self.hover == LoginHover::ArrowBtn,
            self.pressed == LoginHover::ArrowBtn,
        );

        // Glossy blue primary Sign In button ("로그인" / "Sign In")
        let sign_label = match lang {
            Language::Korean => "로그인 (Sign In)",
            Language::English => "Sign In",
        };
        draw_aero_button(
            canvas,
            lay.sign_in_btn,
            sign_label,
            true,
            self.hover == LoginHover::SignInBtn,
            self.pressed == LoginHover::SignInBtn,
            false,
            font,
        );

        // Bottom hint line inside card
        let hint = match lang {
            Language::Korean => "Enter 또는 로그인 클릭 (암호 선택)",
            Language::English => "Press Enter or click Sign In",
        };
        let (hw, _) = font.measure_str(12, hint);
        let hx = lay.card.x + (lay.card.w as i32 - hw as i32) / 2;
        let hy = lay.sign_in_btn.bottom() + 8;
        if hy + 14 < lay.card.bottom() {
            canvas.draw_text_clipped(font, 12, lay.card.inset(8, 4), hx, hy, hint, 0xB8D8_ECFF);
        }

        // Bottom-left Language pill ("한국어 / EN")
        draw_glass_pill_button(
            canvas,
            lay.lang_btn,
            match lang {
                Language::Korean => "한국어 / EN",
                Language::English => "EN / 한국어",
            },
            self.hover == LoginHover::LangBtn,
            self.pressed == LoginHover::LangBtn,
            false,
            font,
        );

        // Bottom-right glossy Power button (Restart / Shutdown)
        draw_power_button(
            canvas,
            lay.power_btn,
            lang,
            self.hover == LoginHover::PowerBtn || self.power_menu_open,
            self.pressed == LoginHover::PowerBtn,
            font,
        );

        // Expanded Power popup menu (Restart / Shut Down)
        if self.power_menu_open {
            let pop_opts = AeroGlassOptions {
                theme,
                blur_radius: blur_radius.min(6),
                opacity: 205,
                r_tl: 7,
                r_tr: 7,
                r_br: 7,
                r_bl: 7,
                focused: true,
                draw_shadow: true,
                draw_reflections: true,
                draw_borders: true,
                custom_tint: Some(palette.taskbar_tint),
            };
            draw_aero_glass_panel_ex(canvas, lay.power_popup, pop_opts);

            draw_power_menu_row(
                canvas,
                lay.restart_item,
                tr(lang, TextKey::PowerRestart),
                self.hover == LoginHover::RestartItem,
                false,
                font,
            );
            draw_power_menu_row(
                canvas,
                lay.shutdown_item,
                tr(lang, TextKey::PowerShutDown),
                self.hover == LoginHover::ShutdownItem,
                true,
                font,
            );
        }

        // Bottom centered Windows 7-style subtle edition branding
        let footer = "Astralis OS 1.0 • Pure Rust Aero Glass";
        let (ftw, _) = font.measure_str(12, footer);
        let ftx = (w as i32 - ftw as i32) / 2;
        let fty = (h as i32 - 34).max(lay.card.bottom() + 6);
        if ftx > lay.lang_btn.right() + 8 && ftx + ftw as i32 + 8 < lay.power_btn.x {
            canvas.draw_text(font, 12, ftx, fty, footer, 0xB8E4_F4FF);
        }
    }

    /// Processes keyboard and mouse input on the Login Screen, emitting [`DesktopEvent`]s.
    pub fn handle_input(
        &mut self,
        event: InputEvent,
        screen_w: u32,
        screen_h: u32,
    ) -> Vec<DesktopEvent> {
        let mut events = Vec::new();
        if self.logged_in {
            return events;
        }
        let lay = self.layout(screen_w, screen_h);

        match event {
            InputEvent::KeyDown { code, ch, .. } => match code {
                KeyCode::Enter => {
                    self.complete_login(&mut events);
                }
                KeyCode::Escape => {
                    if self.power_menu_open {
                        self.power_menu_open = false;
                    } else {
                        self.password.clear();
                    }
                }
                KeyCode::Backspace => {
                    if self.password_focused {
                        self.password.pop();
                    }
                }
                KeyCode::HangulToggle => {
                    events.push(DesktopEvent::ToggleLanguage);
                }
                _ => {
                    if self.password_focused {
                        if let Some(c) = ch {
                            if !c.is_control() && self.password.chars().count() < 48 {
                                self.password.push(c);
                            }
                        }
                    }
                }
            },
            InputEvent::MouseMove { x, y, .. } => {
                self.hover = self.hit_test(lay, x, y);
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let prev = self.last_buttons;
                self.last_buttons = buttons;
                let left_pressed = buttons.left && !prev.left;
                let left_released = !buttons.left && prev.left;

                self.hover = self.hit_test(lay, x, y);

                if left_pressed {
                    self.pressed = self.hover;
                    match self.hover {
                        LoginHover::PasswordBox => {
                            self.password_focused = true;
                            self.power_menu_open = false;
                        }
                        LoginHover::PowerBtn => {}
                        LoginHover::RestartItem | LoginHover::ShutdownItem => {}
                        _ => {
                            self.power_menu_open = false;
                        }
                    }
                } else if left_released {
                    let released_over = self.hit_test(lay, x, y);
                    let target = if self.pressed == released_over {
                        released_over
                    } else {
                        LoginHover::None
                    };
                    self.pressed = LoginHover::None;

                    match target {
                        LoginHover::SignInBtn | LoginHover::ArrowBtn | LoginHover::Avatar => {
                            self.complete_login(&mut events);
                        }
                        LoginHover::LangBtn => {
                            events.push(DesktopEvent::ToggleLanguage);
                        }
                        LoginHover::PowerBtn => {
                            self.power_menu_open = !self.power_menu_open;
                        }
                        LoginHover::RestartItem => {
                            self.power_menu_open = false;
                            events.push(DesktopEvent::Reboot);
                        }
                        LoginHover::ShutdownItem => {
                            self.power_menu_open = false;
                            events.push(DesktopEvent::Shutdown);
                        }
                        _ => {}
                    }
                }
            }
            InputEvent::KeyUp { .. } | InputEvent::MouseScroll { .. } | InputEvent::Tick { .. } => {
            }
        }

        events
    }

    fn complete_login(&mut self, events: &mut Vec<DesktopEvent>) {
        self.logged_in = true;
        self.power_menu_open = false;
        self.password.clear();
        events.push(DesktopEvent::LoggedIn);
    }

    fn hit_test(&self, lay: LoginLayout, x: i32, y: i32) -> LoginHover {
        if self.power_menu_open {
            if lay.restart_item.contains(x, y) {
                return LoginHover::RestartItem;
            }
            if lay.shutdown_item.contains(x, y) {
                return LoginHover::ShutdownItem;
            }
        }
        if lay.sign_in_btn.contains(x, y) {
            LoginHover::SignInBtn
        } else if lay.arrow_btn.contains(x, y) {
            LoginHover::ArrowBtn
        } else if lay.password_box.contains(x, y) {
            LoginHover::PasswordBox
        } else if lay.avatar.contains(x, y) {
            LoginHover::Avatar
        } else if lay.lang_btn.contains(x, y) {
            LoginHover::LangBtn
        } else if lay.power_btn.contains(x, y) {
            LoginHover::PowerBtn
        } else {
            LoginHover::None
        }
    }
}

#[inline]
const fn popup_popup_inner_w(popup: Rect) -> u32 {
    popup.w.saturating_sub(12)
}

fn draw_glossy_blue_arrow_button(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    hovered: bool,
    pressed: bool,
) {
    if rect.is_empty() {
        return;
    }
    let r = 4u32;
    if hovered && !pressed {
        canvas.fill_rounded_rect(rect.outset(2, 2), r + 2, 0x6040_C4FF);
    }
    let half = (rect.h / 2).max(1);
    let top = Rect::new(rect.x, rect.y, rect.w, half);
    let bot = Rect::new(rect.x, rect.y + half as i32, rect.w, rect.h - half);
    let (t0, t1, b0, b1) = if pressed {
        (0xFF4C_9EE0, 0xFF24_70B4, 0xFF14_5898, 0xFF2C_82C8)
    } else if hovered {
        (0xFFB4_ECFF, 0xFF50_B4F8, 0xFF1A_82D8, 0xFF56_C4FF)
    } else {
        (0xFF94_DCFF, 0xFF3E_9AE8, 0xFF18_6CC0, 0xFF42_A2EA)
    };
    canvas.fill_rounded_gradient_v_corners(top, r, r, 0, 0, t0, t1);
    canvas.fill_rounded_gradient_v_corners(bot, 0, 0, r, r, b0, b1);
    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, r.saturating_sub(1), 0xA8FF_FFFF);
    }
    canvas.stroke_rounded_rect(rect, r, 0xFF10_4274);
    draw_right_arrow(canvas, rect, 0xFFFF_FFFF);
}

fn draw_glass_pill_button(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    label: &str,
    hovered: bool,
    pressed: bool,
    danger: bool,
    font: &FontRenderer<'_>,
) {
    if rect.is_empty() {
        return;
    }
    let r = 5u32;
    if hovered && !pressed {
        let glow = if danger { 0x52FF_4838 } else { 0x4844_B8FF };
        canvas.fill_rounded_rect(rect.outset(2, 2), r + 2, glow);
    }
    let half = (rect.h / 2).max(1);
    let top = Rect::new(rect.x, rect.y, rect.w, half);
    let bot = Rect::new(rect.x, rect.y + half as i32, rect.w, rect.h - half);
    let (t0, t1, b0, b1) = if danger {
        if hovered {
            (0xE8F6_8E84, 0xE8DC_4034, 0xECBA_1A12, 0xECE0_4638)
        } else {
            (0xCCE0_766E, 0xCCC0_362E, 0xD498_1C16, 0xD4B8_382E)
        }
    } else if pressed {
        (0xB828_547E, 0xB818_3A5C, 0xC40E_2842, 0xC41C_446A)
    } else if hovered {
        (0xCC64_A8DC, 0xCC30_74B0, 0xD016_4E84, 0xD038_84C2)
    } else {
        (0x983C_6288, 0x981E_3C5C, 0xA810_243A, 0xA820_3E5C)
    };
    canvas.fill_rounded_gradient_v_corners(top, r, r, 0, 0, t0, t1);
    canvas.fill_rounded_gradient_v_corners(bot, 0, 0, r, r, b0, b1);
    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, r.saturating_sub(1), 0x80FF_FFFF);
    }
    canvas.stroke_rounded_rect(rect, r, 0xC008_1828);

    let (tw, th) = font.measure_str(13, label);
    let tx = rect.x + (rect.w as i32 - tw as i32) / 2;
    let ty = rect.y + (rect.h as i32 - th as i32) / 2;
    canvas.draw_text_clipped(font, 13, rect.inset(4, 1), tx, ty, label, 0xFFFF_FFFF);
}

fn draw_power_button(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    lang: Language,
    hovered: bool,
    pressed: bool,
    font: &FontRenderer<'_>,
) {
    draw_glass_pill_button(canvas, rect, "", hovered, pressed, true, font);
    let icon_cx = rect.x + 18;
    let icon_cy = rect.y + (rect.h as i32) / 2;
    draw_power_icon(canvas, icon_cx, icon_cy, 6, 0xFFFF_FFFF);

    let label = match lang {
        Language::Korean => "전원",
        Language::English => "Power",
    };
    let (_, th) = font.measure_str(13, label);
    let ty = rect.y + (rect.h as i32 - th as i32) / 2;
    let text_clip = Rect::from_ltrb(rect.x + 30, rect.y, rect.right() - 6, rect.bottom());
    canvas.draw_text_clipped(font, 13, text_clip, rect.x + 32, ty, label, 0xFFFF_FFFF);
}

fn draw_power_menu_row(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    label: &str,
    hovered: bool,
    danger: bool,
    font: &FontRenderer<'_>,
) {
    if hovered {
        let (t0, t1, border) = if danger {
            (0xD8E8_6458, 0xD8B4_261E, 0xE8FF_9890)
        } else {
            (0xC85C_AEEC, 0xC824_70B8, 0xE0A8_DCFF)
        };
        canvas.fill_rounded_gradient_v(rect, 4, t0, t1);
        canvas.stroke_rounded_rect(rect, 4, border);
    }
    let (_, th) = font.measure_str(13, label);
    let ty = rect.y + (rect.h as i32 - th as i32) / 2;
    canvas.draw_text_clipped(
        font,
        13,
        rect.inset(8, 2),
        rect.x + 10,
        ty,
        label,
        0xFFFF_FFFF,
    );
}
