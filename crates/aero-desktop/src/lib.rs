//! Windows Vista / Windows 7 Aero Desktop Shell & Login Screen (`aero-desktop`).
//!
//! Provides:
//! - Authentic Windows 7 Aero Logon Screen over the Astralis Aurora wallpaper ([`LoginScreen`])
//! - 40px Glossy Aero Glass Taskbar, Start Orb, Pinned/Running glass pills, Aero Peek hover
//!   previews with mini close `✕`, System Tray (Auto-Update shield, Network, `한`/`EN`, Clock,
//!   12px Show Desktop peek strip), and frosted-glass Calendar Popup ([`Taskbar`], [`CalendarPopup`])
//! - Two-column Aero Glass Start Menu with live Korean (`HangulIme`) & English search ([`StartMenu`])
//! - Procedural 32x32 Aero icons, desktop icon grid, frosted-glass Context Menu ([`ContextMenu`]),
//!   and main compositor/input coordinator ([`AeroDesktop`])
//!
//! `#![cfg_attr(not(test), no_std)]`, `extern crate alloc;`, zero external crate dependencies.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod desktop;
pub mod icons;
pub mod login;
pub mod start_menu;
pub mod taskbar;
pub mod types;

pub use aero_wm::{AeroDwm, Canvas, Rect, Window, WindowId, WindowManager, WindowState};
pub use astralis_abi::{
    AeroThemeColor, BootFirmware, InputEvent, KeyCode, Language, Modifiers, MouseButtons,
    SystemAction, SystemTime,
};
pub use astralis_font::FontRenderer;

pub use desktop::{AeroDesktop, ContextMenu, ContextMenuAction};
pub use icons::{
    draw_app_icon, draw_mini_close_x, draw_network_icon, draw_power_icon, draw_right_arrow,
    draw_search_magnifier, draw_update_shield_icon, draw_user_avatar,
};
pub use login::{LoginLayout, LoginScreen};
pub use start_menu::{StartMenu, StartMenuLayout, StartQuickLink};
pub use taskbar::{
    days_in_month, is_leap_year, weekday_of, AeroPeekState, CalendarLayout, CalendarPopup,
    Taskbar, TaskbarAction, TaskbarItem, TaskbarLayout,
};
pub use types::{DesktopAppId, DesktopEvent, DesktopStatusInfo, TASKBAR_HEIGHT};

#[cfg(test)]
mod tests {
    use super::*;
    use aero_wm::alpha_of;
    use alloc::string::ToString;
    use alloc::vec;
    use alloc::vec::Vec;

    fn sample_status(lang: Language) -> DesktopStatusInfo {
        DesktopStatusInfo {
            username: "user".to_string(),
            hostname: "ASTRALIS-PC".to_string(),
            language: lang,
            ime_hangul: lang == Language::Korean,
            net_connected: true,
            net_ip: [10, 0, 2, 15],
            update_available: Some("1.0.1".to_string()),
            firmware: BootFirmware::Uefi,
            active_slot: 0,
            time: SystemTime {
                year: 2026,
                month: 12,
                day: 26,
                hour: 19,
                minute: 30,
                second: 45,
                weekday: 6,
                tz_offset_minutes: 540,
            },
            is_live_mode: true,
        }
    }

    fn click_left(
        desk: &mut AeroDesktop,
        x: i32,
        y: i32,
        status: &DesktopStatusInfo,
        tick: u64,
    ) -> Vec<DesktopEvent> {
        let mut all = desk.handle_input(
            InputEvent::MouseButton {
                buttons: MouseButtons {
                    left: true,
                    right: false,
                    middle: false,
                },
                x,
                y,
            },
            status,
            tick,
        );
        let rel = desk.handle_input(
            InputEvent::MouseButton {
                buttons: MouseButtons::default(),
                x,
                y,
            },
            status,
            tick + 1,
        );
        all.extend(rel);
        all
    }

    fn click_right(
        desk: &mut AeroDesktop,
        x: i32,
        y: i32,
        status: &DesktopStatusInfo,
        tick: u64,
    ) -> Vec<DesktopEvent> {
        let mut all = desk.handle_input(
            InputEvent::MouseButton {
                buttons: MouseButtons {
                    left: false,
                    right: true,
                    middle: false,
                },
                x,
                y,
            },
            status,
            tick,
        );
        let rel = desk.handle_input(
            InputEvent::MouseButton {
                buttons: MouseButtons::default(),
                x,
                y,
            },
            status,
            tick + 1,
        );
        all.extend(rel);
        all
    }

    fn type_ascii_keys(desk: &mut AeroDesktop, text: &str, status: &DesktopStatusInfo, tick: u64) {
        for (i, ch) in text.chars().enumerate() {
            let _ = desk.handle_input(
                InputEvent::KeyDown {
                    code: KeyCode::A,
                    ch: Some(ch),
                    modifiers: Modifiers::default(),
                },
                status,
                tick + i as u64,
            );
        }
    }

    // ------------------------------------------------------------------------
    // 1. Login Screen Render + Enter/Click Login Transition + Language + Power
    // ------------------------------------------------------------------------

    #[test]
    fn login_screen_render_and_enter_or_click_transitions() {
        let font = FontRenderer::fallback();
        let w = 1280u32;
        let h = 800u32;
        let mut fb = vec![0u32; (w * h) as usize];

        // A. Render Login Screen in both Korean and English, verify language toggle & power popup & click Sign In
        let mut desk = AeroDesktop::new(w, h, AeroThemeColor::Sky);
        assert!(!desk.is_logged_in());

        let ko = sample_status(Language::Korean);
        let en = sample_status(Language::English);
        desk.render(&mut fb, w, h, &font, &ko, 10, |_, _, _, _, _| {});
        assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
        let ko_frame = fb.clone();

        desk.render(&mut fb, w, h, &font, &en, 35, |_, _, _, _, _| {});
        assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
        assert_ne!(ko_frame, fb, "login screen should visibly change between KR and EN");

        let lay = desk.login.layout(w, h);

        // Click bottom-left Language pill -> ToggleLanguage
        let ev_lang = click_left(
            &mut desk,
            lay.lang_btn.x + 20,
            lay.lang_btn.y + 12,
            &ko,
            40,
        );
        assert_eq!(ev_lang, vec![DesktopEvent::ToggleLanguage]);

        // Click bottom-right Power button -> opens popup -> click Restart -> Reboot
        let _ = click_left(
            &mut desk,
            lay.power_btn.x + 20,
            lay.power_btn.y + 12,
            &ko,
            50,
        );
        assert!(desk.login.is_power_menu_open());
        desk.render(&mut fb, w, h, &font, &ko, 55, |_, _, _, _, _| {});
        let ev_reboot = click_left(
            &mut desk,
            lay.restart_item.x + 20,
            lay.restart_item.y + 10,
            &ko,
            60,
        );
        assert_eq!(ev_reboot, vec![DesktopEvent::Reboot]);

        // Open Power popup again -> click Shut Down -> Shutdown
        let _ = click_left(
            &mut desk,
            lay.power_btn.x + 20,
            lay.power_btn.y + 12,
            &ko,
            70,
        );
        let ev_shut = click_left(
            &mut desk,
            lay.shutdown_item.x + 20,
            lay.shutdown_item.y + 10,
            &ko,
            80,
        );
        assert_eq!(ev_shut, vec![DesktopEvent::Shutdown]);

        // Type optional password then click Sign In -> LoggedIn!
        type_ascii_keys(&mut desk, "1234", &ko, 90);
        assert_eq!(desk.login.password(), "1234");
        let ev_login = click_left(
            &mut desk,
            lay.sign_in_btn.x + 30,
            lay.sign_in_btn.y + 12,
            &ko,
            100,
        );
        assert_eq!(ev_login, vec![DesktopEvent::LoggedIn]);
        assert!(desk.is_logged_in());

        // B. Fresh Login Screen: empty password + Enter transitions directly to Desktop!
        let mut desk2 = AeroDesktop::new(w, h, AeroThemeColor::Aurora);
        assert!(!desk2.is_logged_in());
        let ev_enter = desk2.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::Enter,
                ch: Some('\n'),
                modifiers: Modifiers::default(),
            },
            &ko,
            10,
        );
        assert_eq!(ev_enter, vec![DesktopEvent::LoggedIn]);
        assert!(desk2.is_logged_in());

        // C. bypass_login() skips straight into Desktop (Live Desktop mode)
        let mut desk3 = AeroDesktop::new(w, h, AeroThemeColor::Emerald);
        desk3.bypass_login();
        assert!(desk3.is_logged_in());
    }

    // ------------------------------------------------------------------------
    // 2. Full-Frame Desktop Rendering at 1280x800 (KR & EN, All Overlays)
    // ------------------------------------------------------------------------

    #[test]
    fn desktop_full_frame_rendering_1280x800_korean_and_english_all_overlays() {
        let font = FontRenderer::fallback();
        let w = 1280u32;
        let h = 800u32;
        let mut fb = vec![0u32; (w * h) as usize];

        let mut desk = AeroDesktop::new(w, h, AeroThemeColor::Sky);
        desk.bypass_login();

        let w_exp = desk.open_window(DesktopAppId::Explorer, "파일 탐색기", 520, 340);
        let w_term = desk.open_window(DesktopAppId::Terminal, "Astralis 터미널", 540, 360);
        let w_calc = desk.open_window(DesktopAppId::Calculator, "계산기", 340, 420);

        for lang in [Language::Korean, Language::English] {
            let status = sample_status(lang);

            // Base desktop with 3 open Aero windows; verify callback gets all 3 client areas!
            let mut rendered_apps: Vec<(WindowId, DesktopAppId, bool)> = Vec::new();
            desk.render(&mut fb, w, h, &font, &status, 100, |wid, app, canvas, rect, focused| {
                rendered_apps.push((wid, app, focused));
                canvas.fill_rect(rect, 0xFFF4_F8FC);
            });
            assert_eq!(rendered_apps.len(), 3);
            assert!(rendered_apps.contains(&(w_exp, DesktopAppId::Explorer, false)));
            assert!(rendered_apps.contains(&(w_term, DesktopAppId::Terminal, false)));
            assert!(rendered_apps.contains(&(w_calc, DesktopAppId::Calculator, true)));
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
            let base_frame = fb.clone();

            // Render with Start Menu open
            desk.open_start_menu(status.ime_hangul);
            desk.render(&mut fb, w, h, &font, &status, 120, |_, _, _, _, _| {});
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
            assert_ne!(fb, base_frame, "Start Menu should visibly render over desktop");
            desk.close_start_menu();

            // Render with Aero Peek hover preview over Terminal taskbar pill
            let tb = desk.taskbar_layout(lang);
            let term_item = tb
                .items
                .iter()
                .find(|it| it.app == DesktopAppId::Terminal)
                .expect("Terminal pill present on taskbar");
            let _ = desk.handle_input(
                InputEvent::MouseMove {
                    x: term_item.rect.x + 12,
                    y: term_item.rect.y + 12,
                    dx: 0,
                    dy: 0,
                    absolute: true,
                },
                &status,
                130,
            );
            assert!(desk.taskbar.active_peek().is_some());
            desk.render(&mut fb, w, h, &font, &status, 135, |_, _, _, _, _| {});
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
            assert_ne!(fb, base_frame, "Aero Peek card should visibly render");
            desk.taskbar.clear_peek();

            // Render with Calendar Popup open
            desk.toggle_calendar(status.time);
            assert!(desk.calendar.is_open());
            desk.render(&mut fb, w, h, &font, &status, 140, |_, _, _, _, _| {});
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
            assert_ne!(fb, base_frame, "Calendar popup should visibly render");
            desk.calendar.close();

            // Render with Right-Click Desktop Context Menu open
            desk.context_menu.open_at(640, 320);
            desk.render(&mut fb, w, h, &font, &status, 150, |_, _, _, _, _| {});
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
            assert_ne!(fb, base_frame, "Context menu should visibly render");
            desk.context_menu.close();
        }

        // Verify all 6 Aero themes + blur/opacity + resize render cleanly
        let status = sample_status(Language::Korean);
        for theme in AeroThemeColor::ALL {
            desk.set_theme(theme);
            desk.set_blur(5);
            desk.set_opacity(180);
            desk.render(&mut fb, w, h, &font, &status, 200, |_, _, _, _, _| {});
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
        }

        // Dynamic resize to 1024x768 must never panic
        let mut small_fb = vec![0u32; 1024 * 768];
        desk.render(&mut small_fb, 1024, 768, &font, &status, 210, |_, _, _, _, _| {});
        assert_eq!(desk.screen_size(), (1024, 768));
        assert!(small_fb.iter().all(|&px| alpha_of(px) == 0xFF));
    }

    // ------------------------------------------------------------------------
    // 3. Start Menu Live Search Filtering (Korean 2-Beolsik & English)
    // ------------------------------------------------------------------------

    #[test]
    fn start_menu_live_search_korean_and_english_filtering() {
        let mut desk = AeroDesktop::new(1280, 800, AeroThemeColor::Sky);
        desk.bypass_login();
        let ko = sample_status(Language::Korean);
        let en = sample_status(Language::English);

        // A. Live 2-Beolsik Hangul typing: "xjalsjf" -> "터미널" -> filters to Terminal!
        desk.open_start_menu(true);
        assert_eq!(desk.start_menu.filtered_apps().len(), 8);
        type_ascii_keys(&mut desk, "xjalsjf", &ko, 10);
        assert_eq!(desk.start_menu.search_query(), "터미널");
        assert_eq!(desk.start_menu.filtered_apps(), vec![DesktopAppId::Terminal]);

        // Pressing Enter launches Terminal and closes Start Menu!
        let ev_launch = desk.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::Enter,
                ch: Some('\n'),
                modifiers: Modifiers::default(),
            },
            &ko,
            30,
        );
        assert_eq!(ev_launch, vec![DesktopEvent::LaunchApp(DesktopAppId::Terminal)]);
        assert!(!desk.start_menu.is_open());

        // B. Live 2-Beolsik Hangul typing: "djqepdlxm" -> "업데이트" -> filters to AutoUpdate!
        desk.open_start_menu(true);
        type_ascii_keys(&mut desk, "djqepdlxm", &ko, 40);
        assert_eq!(desk.start_menu.search_query(), "업데이트");
        assert_eq!(desk.start_menu.filtered_apps(), vec![DesktopAppId::AutoUpdate]);

        // Step-by-step Backspace decomposes last Hangul syllable cleanly
        let _ = desk.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::Backspace,
                ch: None,
                modifiers: Modifiers::default(),
            },
            &ko,
            55,
        );
        assert_eq!(desk.start_menu.search_query(), "업데이ㅌ");

        // C. English search: "calc" -> Calculator
        desk.open_start_menu(false);
        type_ascii_keys(&mut desk, "calc", &en, 60);
        assert_eq!(desk.start_menu.search_query(), "calc");
        assert_eq!(desk.start_menu.filtered_apps(), vec![DesktopAppId::Calculator]);

        // D. English search: "expl" -> Explorer
        desk.start_menu.clear_search();
        type_ascii_keys(&mut desk, "expl", &en, 80);
        assert_eq!(desk.start_menu.search_query(), "expl");
        assert_eq!(desk.start_menu.filtered_apps(), vec![DesktopAppId::Explorer]);

        // E. Direct Korean string query check as well
        desk.start_menu.set_search_query("터미널");
        assert_eq!(desk.start_menu.filtered_apps(), vec![DesktopAppId::Terminal]);
        desk.start_menu.set_search_query("업데이트");
        assert_eq!(desk.start_menu.filtered_apps(), vec![DesktopAppId::AutoUpdate]);

        // F. Right-column Power buttons (Shut Down & Restart)
        let lay = desk.start_menu.layout(1280, 800, TASKBAR_HEIGHT);
        let ev_restart = click_left(
            &mut desk,
            lay.restart_btn.x + 10,
            lay.restart_btn.y + 10,
            &ko,
            100,
        );
        assert_eq!(ev_restart, vec![DesktopEvent::Reboot]);
        assert!(!desk.start_menu.is_open());

        desk.open_start_menu(true);
        let lay2 = desk.start_menu.layout(1280, 800, TASKBAR_HEIGHT);
        let ev_shutdown = click_left(
            &mut desk,
            lay2.shutdown_btn.x + 10,
            lay2.shutdown_btn.y + 10,
            &ko,
            110,
        );
        assert_eq!(ev_shutdown, vec![DesktopEvent::Shutdown]);
    }

    // ------------------------------------------------------------------------
    // 4. Taskbar Start Orb, Show Desktop, Language/IME, Calendar, Aero Peek,
    //    Window Drag/Aero Snap/Close, Desktop Icons & Context Menu
    // ------------------------------------------------------------------------

    #[test]
    fn taskbar_interactions_window_snap_close_and_desktop_icon_launch() {
        let mut desk = AeroDesktop::new(1280, 800, AeroThemeColor::Sky);
        desk.bypass_login();
        let ko = sample_status(Language::Korean);

        // 1. Taskbar Start Orb click toggles Start Menu open & closed
        let tb = desk.taskbar_layout(Language::Korean);
        let orb_x = tb.start_orb_center.0;
        let orb_y = tb.start_orb_center.1;
        assert!(!desk.start_menu.is_open());
        let _ = click_left(&mut desk, orb_x, orb_y, &ko, 10);
        assert!(desk.start_menu.is_open());
        let _ = click_left(&mut desk, orb_x, orb_y, &ko, 20);
        assert!(!desk.start_menu.is_open());

        // 2. Language & IME tray pill toggle
        let ev_lang = click_left(
            &mut desk,
            tb.lang_rect.x + 10,
            tb.lang_rect.y + 10,
            &ko,
            30,
        );
        assert_eq!(ev_lang, vec![DesktopEvent::ToggleLanguage]);
        let ev_ime = click_right(
            &mut desk,
            tb.lang_rect.x + 10,
            tb.lang_rect.y + 10,
            &ko,
            40,
        );
        assert_eq!(ev_ime, vec![DesktopEvent::ToggleIme]);

        // 3. Auto-Update tray shield click opens AutoUpdate
        let ev_upd = click_left(
            &mut desk,
            tb.update_rect.x + 10,
            tb.update_rect.y + 10,
            &ko,
            50,
        );
        assert_eq!(ev_upd, vec![DesktopEvent::LaunchApp(DesktopAppId::AutoUpdate)]);

        // 4. Clock click toggles Calendar popup + month navigation & calendar math
        assert_eq!(weekday_of(2026, 12, 26), 6); // Saturday
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2026));

        let _ = click_left(&mut desk, tb.clock_rect.x + 20, tb.clock_rect.y + 10, &ko, 60);
        assert!(desk.calendar.is_open());
        assert_eq!(desk.calendar.view_year_month(), (2026, 12));
        let cal_lay = desk.calendar.layout(1280, 800, TASKBAR_HEIGHT);
        let _ = click_left(
            &mut desk,
            cal_lay.next_month_btn.x + 5,
            cal_lay.next_month_btn.y + 5,
            &ko,
            70,
        );
        assert_eq!(desk.calendar.view_year_month(), (2027, 1));
        let _ = click_left(&mut desk, tb.clock_rect.x + 20, tb.clock_rect.y + 10, &ko, 80);
        assert!(!desk.calendar.is_open());

        // 5. Desktop Icon single-click + Enter launch AND double-click launch!
        let term_icon = desk.desktop_icon_rect(DesktopAppId::Terminal);
        let ev_sel = click_left(&mut desk, term_icon.x + 20, term_icon.y + 20, &ko, 100);
        assert!(ev_sel.is_empty());
        assert_eq!(desk.selected_desktop_icon(), Some(DesktopAppId::Terminal));
        let ev_enter_launch = desk.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::Enter,
                ch: Some('\n'),
                modifiers: Modifiers::default(),
            },
            &ko,
            110,
        );
        assert_eq!(
            ev_enter_launch,
            vec![DesktopEvent::LaunchApp(DesktopAppId::Terminal)]
        );

        let calc_icon = desk.desktop_icon_rect(DesktopAppId::Calculator);
        let _ = click_left(&mut desk, calc_icon.x + 20, calc_icon.y + 20, &ko, 200);
        let ev_dbl = click_left(&mut desk, calc_icon.x + 20, calc_icon.y + 20, &ko, 250);
        assert_eq!(ev_dbl, vec![DesktopEvent::LaunchApp(DesktopAppId::Calculator)]);

        // 6. Right-click empty desktop -> Context Menu -> Personalize emits OpenDesktopContextAction
        let _ = click_right(&mut desk, 600, 300, &ko, 300);
        assert!(desk.context_menu.is_open());
        let ctx_items = desk.context_menu.item_rects(1280, 800, TASKBAR_HEIGHT);
        let (_, pers_rect) = ctx_items
            .iter()
            .find(|&&(act, _)| act == ContextMenuAction::Personalize)
            .copied()
            .unwrap();
        let ev_ctx = click_left(&mut desk, pers_rect.x + 15, pers_rect.y + 10, &ko, 310);
        assert_eq!(
            ev_ctx,
            vec![DesktopEvent::OpenDesktopContextAction(DesktopAppId::ControlPanel)]
        );
        assert!(!desk.context_menu.is_open());

        // 7. Open two windows -> Show Desktop 12px strip minimizes all, then restores all!
        let w1 = desk.open_window(DesktopAppId::Explorer, "파일 탐색기", 500, 340);
        let w2 = desk.open_window(DesktopAppId::Notepad, "메모장", 460, 320);
        assert_eq!(desk.dwm.wm.window(w1).unwrap().state, WindowState::Normal);
        assert_eq!(desk.dwm.wm.window(w2).unwrap().state, WindowState::Normal);

        let sd = desk.taskbar_layout(Language::Korean).show_desktop_rect;
        let _ = click_left(&mut desk, sd.x + 4, sd.y + 15, &ko, 400);
        assert!(desk.is_show_desktop_active());
        assert_eq!(desk.dwm.wm.window(w1).unwrap().state, WindowState::Minimized);
        assert_eq!(desk.dwm.wm.window(w2).unwrap().state, WindowState::Minimized);

        let _ = click_left(&mut desk, sd.x + 4, sd.y + 15, &ko, 410);
        assert!(!desk.is_show_desktop_active());
        assert_eq!(desk.dwm.wm.window(w1).unwrap().state, WindowState::Normal);
        assert_eq!(desk.dwm.wm.window(w2).unwrap().state, WindowState::Normal);

        // 8. Client-area click & keyboard forwarding to focused app (w2 = Notepad)
        let w2_client = desk.dwm.wm.window(w2).unwrap().client_rect();
        let ev_client = click_left(
            &mut desk,
            w2_client.x + 20,
            w2_client.y + 20,
            &ko,
            420,
        );
        assert!(ev_client.iter().any(|e| matches!(
            e,
            DesktopEvent::ForwardToApp { win_id, app, .. }
            if *win_id == w2 && *app == DesktopAppId::Notepad
        )));

        // 9. Window drag to left screen edge -> Aero Snap Left!
        let w2_tb = desk.dwm.wm.window(w2).unwrap().titlebar_rect();
        let _ = desk.handle_input(
            InputEvent::MouseButton {
                buttons: MouseButtons {
                    left: true,
                    right: false,
                    middle: false,
                },
                x: w2_tb.x + 40,
                y: w2_tb.y + 12,
            },
            &ko,
            430,
        );
        let _ = desk.handle_input(
            InputEvent::MouseMove {
                x: 4,
                y: 260,
                dx: 0,
                dy: 0,
                absolute: true,
            },
            &ko,
            435,
        );
        assert!(desk.dwm.wm.snap_preview_rect().is_some());
        let _ = desk.handle_input(
            InputEvent::MouseButton {
                buttons: MouseButtons::default(),
                x: 4,
                y: 260,
            },
            &ko,
            440,
        );
        assert_eq!(desk.dwm.wm.window(w2).unwrap().state, WindowState::SnappedLeft);
        assert_eq!(desk.dwm.wm.window(w2).unwrap().rect, Rect::new(0, 0, 640, 760));

        // 10. Caption Close button closes w2 and emits WindowClosed(w2)!
        let close_btn = desk.dwm.wm.window(w2).unwrap().caption_rects().close;
        let ev_close = click_left(&mut desk, close_btn.x + 10, close_btn.y + 8, &ko, 450);
        assert!(ev_close.contains(&DesktopEvent::WindowClosed(w2)));
        assert!(desk.dwm.wm.window(w2).is_none());
        assert_eq!(desk.app_for_window(w2), None);

        // 11. Aero Peek hover over Explorer taskbar button + mini red `✕` closes w1!
        let tb_after = desk.taskbar_layout(Language::Korean);
        let exp_pill = tb_after
            .items
            .iter()
            .find(|it| it.app == DesktopAppId::Explorer)
            .unwrap();
        let _ = desk.handle_input(
            InputEvent::MouseMove {
                x: exp_pill.rect.x + 15,
                y: exp_pill.rect.y + 15,
                dx: 0,
                dy: 0,
                absolute: true,
            },
            &ko,
            460,
        );
        let peek_close = desk.taskbar.active_peek().expect("Aero Peek should appear").close_rect;
        let ev_peek_close = click_left(
            &mut desk,
            peek_close.x + 6,
            peek_close.y + 6,
            &ko,
            470,
        );
        assert_eq!(ev_peek_close, vec![DesktopEvent::WindowClosed(w1)]);
        assert!(desk.open_windows().is_empty());
    }

    // ------------------------------------------------------------------------
    // 5. Procedural Icons, Responsive Wrapping (640x480), Edge/Zero Guards
    // ------------------------------------------------------------------------

    #[test]
    fn procedural_icons_and_responsive_small_resolutions_never_panic() {
        let mut icon_fb = vec![0xFF10_2030u32; 64 * 64];
        for sz in [12u32, 16, 24, 32, 48] {
            for app in DesktopAppId::ALL {
                icon_fb.fill(0xFF10_2030);
                let mut canvas = Canvas::from_tight(&mut icon_fb, 64, 64);
                draw_app_icon(&mut canvas, app, Rect::new(4, 4, sz, sz));
                let drawn = icon_fb.iter().filter(|&&px| px != 0xFF10_2030).count();
                assert!(drawn > 20, "icon {:?} at {}px should draw visible pixels", app, sz);
                assert!(icon_fb.iter().all(|&px| alpha_of(px) == 0xFF));
            }
        }

        // Responsive 640x480 desktop wraps the 8 desktop icons cleanly into 2 columns above taskbar
        let font = FontRenderer::fallback();
        let status = sample_status(Language::Korean);
        let mut desk = AeroDesktop::new(640, 480, AeroThemeColor::Aurora);
        desk.bypass_login();
        let first_icon = desk.desktop_icon_rect(DesktopAppId::Explorer);
        let last_icon = desk.desktop_icon_rect(DesktopAppId::Calculator);
        assert!(
            last_icon.x > first_icon.x,
            "8 desktop icons should wrap into a second column at 640x480"
        );
        assert!(
            last_icon.bottom() <= (480 - TASKBAR_HEIGHT) as i32,
            "wrapped desktop icon must stay above the 40px taskbar"
        );

        let mut fb = vec![0u32; 640 * 480];
        desk.open_start_menu(true);
        desk.render(&mut fb, 640, 480, &font, &status, 10, |_, _, _, _, _| {});
        assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));

        // Zero-sized framebuffer must be a safe no-op
        let mut empty = Vec::new();
        desk.render(&mut empty, 0, 0, &font, &status, 11, |_, _, _, _, _| {});
    }

    // ------------------------------------------------------------------------
    // 6. Super Key, Start Quick Links, Taskbar Min/Restore, Alt+F4, Scroll, Relative Mouse
    // ------------------------------------------------------------------------

    #[test]
    fn shortcuts_quick_links_taskbar_toggle_and_input_forwarding() {
        let mut desk = AeroDesktop::new(1280, 800, AeroThemeColor::Emerald);
        desk.bypass_login();
        let ko = sample_status(Language::Korean);

        // Relative mouse move clamps cleanly to screen bounds
        let _ = desk.handle_input(
            InputEvent::MouseMove {
                x: 0,
                y: 0,
                dx: 5000,
                dy: -5000,
                absolute: false,
            },
            &ko,
            1,
        );
        assert_eq!(desk.cursor_pos(), (1279, 0));

        // Super key opens Start Menu, clicking Quick Link ("장치 관리자") launches DeviceManager
        let _ = desk.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::LeftSuper,
                ch: None,
                modifiers: Modifiers::default(),
            },
            &ko,
            2,
        );
        assert!(desk.start_menu.is_open());
        let sm_lay = desk.start_menu.layout(1280, 800, TASKBAR_HEIGHT);
        let (_, dm_rect) = sm_lay
            .quick_links
            .iter()
            .find(|&&(ql, _)| ql == StartQuickLink::DeviceManager)
            .copied()
            .unwrap();
        let ev_ql = click_left(&mut desk, dm_rect.x + 12, dm_rect.y + 10, &ko, 3);
        assert_eq!(ev_ql, vec![DesktopEvent::LaunchApp(DesktopAppId::DeviceManager)]);
        assert!(!desk.start_menu.is_open());

        // Open Terminal -> clicking its focused taskbar pill minimizes it; clicking again restores & focuses it!
        let wid = desk.open_window(DesktopAppId::Terminal, "Astralis 터미널", 600, 380);
        let tb = desk.taskbar_layout(Language::Korean);
        let pill = tb
            .items
            .iter()
            .find(|it| it.app == DesktopAppId::Terminal)
            .unwrap()
            .rect;
        let _ = click_left(&mut desk, pill.x + 12, pill.y + 12, &ko, 10);
        assert_eq!(desk.dwm.wm.window(wid).unwrap().state, WindowState::Minimized);

        let ev_restore = click_left(&mut desk, pill.x + 12, pill.y + 12, &ko, 20);
        assert_eq!(ev_restore, vec![DesktopEvent::WindowFocused(wid)]);
        assert_eq!(desk.dwm.wm.window(wid).unwrap().state, WindowState::Normal);

        // MouseScroll over client area forwards to Terminal
        let client = desk.dwm.wm.window(wid).unwrap().client_rect();
        let ev_scroll = desk.handle_input(
            InputEvent::MouseScroll {
                delta_y: -3,
                x: client.x + 30,
                y: client.y + 30,
            },
            &ko,
            25,
        );
        assert!(ev_scroll.iter().any(|e| matches!(
            e,
            DesktopEvent::ForwardToApp {
                win_id,
                app: DesktopAppId::Terminal,
                event: InputEvent::MouseScroll { delta_y: -3, .. },
                ..
            } if *win_id == wid
        )));

        // Alt+F4 closes focused Terminal window cleanly
        let ev_alt_f4 = desk.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::F4,
                ch: None,
                modifiers: Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
            },
            &ko,
            30,
        );
        assert_eq!(ev_alt_f4, vec![DesktopEvent::WindowClosed(wid)]);
        assert!(desk.open_windows().is_empty());
    }
}
