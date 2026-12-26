//! Windows Vista / Windows 7 Aero Glass Compositor (`AeroDWM`), UI widget toolkit,
//! procedural Astralis Aurora wallpaper, Korean 2-Beolsik Hangul IME, and KR/EN localization.
//!
//! Zero external crate dependencies (only workspace `astralis-abi` and `astralis-font`),
//! 100% pure integer / fixed-point math, `#![cfg_attr(not(test), no_std)]`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod canvas;
pub mod glass;
pub mod i18n;
pub mod ime;
pub mod wallpaper;
pub mod widgets;
pub mod wm;

pub use astralis_abi::{AeroThemeColor, DirtyRect, InputEvent, KeyCode, Language, Modifiers, MouseButtons};
pub use astralis_font::{FontAtlas, FontRenderer};

pub use canvas::{
    alpha_of, argb, blend_over, blue_of, darken, green_of, isqrt_u64, lerp_color, lerp_color_frac,
    lighten, red_of, rgb, scale_alpha, with_alpha, Canvas, Rect,
};
pub use glass::{
    blur_buffer_box2, blur_rect_box2, draw_aero_drop_shadow, draw_aero_glass_panel,
    draw_aero_glass_panel_ex, AeroGlassOptions, AeroPalette,
};
pub use i18n::{tr, TextKey};
pub use ime::{HangulIme, ImeMode, ImeOutput};
pub use wallpaper::{render_aurora_wallpaper, render_aurora_wallpaper_to_canvas};
pub use widgets::{
    draw_aero_badge, draw_aero_button, draw_aero_checkbox, draw_aero_cursor, draw_aero_list_row,
    draw_aero_panel_card, draw_aero_progress_bar, draw_aero_separator, draw_aero_slider,
    draw_aero_start_orb, draw_aero_tab, draw_aero_text_input, draw_aero_window,
    window_caption_rects, window_client_rect, window_titlebar_rect, CaptionButton,
    CaptionButtonRects, AERO_BORDER_WIDTH, AERO_CORNER_RADIUS, AERO_TITLEBAR_HEIGHT,
};
pub use wm::{
    AeroDWM, AeroDwm, DamageTracker, ResizeEdge, SnapTarget, Window, WindowHit, WindowId,
    WindowManager, WindowState, WmEvent, AERO_SNAP_EDGE_THRESHOLD,
};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    // ------------------------------------------------------------------------
    // Canvas & Rect Primitives
    // ------------------------------------------------------------------------

    #[test]
    fn rect_operations_and_edge_cases() {
        let a = Rect::new(10, 20, 100, 50);
        assert_eq!(a.right(), 110);
        assert_eq!(a.bottom(), 70);
        assert!(a.contains(10, 20));
        assert!(a.contains(109, 69));
        assert!(!a.contains(110, 20));
        assert!(!a.contains(10, 70));

        let b = Rect::new(60, 40, 100, 80);
        assert_eq!(a.intersect(b), Rect::new(60, 40, 50, 30));
        assert_eq!(a.union(b), Rect::new(10, 20, 150, 100));

        let disjoint = Rect::new(200, 200, 10, 10);
        assert!(a.intersect(disjoint).is_empty());

        assert_eq!(a.inset(5, 10), Rect::new(15, 30, 90, 30));
        assert!(a.inset(60, 0).is_empty());
        assert_eq!(a.outset(4, 2), Rect::new(6, 18, 108, 54));

        assert_eq!(Rect::EMPTY.union(a), a);
        assert_eq!(a.union(Rect::EMPTY), a);
    }

    #[test]
    fn canvas_primitives_aa_corners_clipping_and_glow_text() {
        let w = 160u32;
        let h = 96u32;
        let mut fb = vec![0xFF10_2030u32; (w * h) as usize];
        let font = FontRenderer::fallback();

        let mut canvas = Canvas::from_tight(&mut fb, w, h);

        // Rounded rect has transparent outer corner pixel and opaque center pixel.
        let rr = Rect::new(10, 10, 60, 40);
        canvas.fill_rounded_rect(rr, 8, 0xFFFF_0000);
        assert_eq!(canvas.get_pixel(10, 10), 0xFF10_2030, "outer corner should remain untouched");
        assert_eq!(canvas.get_pixel(40, 30), 0xFFFF_0000, "interior should be solid red");

        // AA circle, line, gradient, stroke, and blit should stay strictly within clip.
        canvas.with_clip(Rect::new(80, 10, 60, 60), |c| {
            c.fill_gradient_v(Rect::new(70, 0, 80, 80), 0xFF20_4080, 0xFF80_C0FF);
            c.fill_gradient_h(Rect::new(80, 50, 60, 10), 0x80FF_FFFF, 0x00FF_FFFF);
            c.draw_circle_aa(110, 35, 14, 0xCC00_FF80);
            c.stroke_rounded_rect(Rect::new(82, 12, 56, 56), 6, 0xFFFF_FFFF);
            c.draw_line(75, 5, 145, 75, 0xFFFF_FF00);
        });
        assert_eq!(canvas.get_pixel(75, 5), 0xFF10_2030, "line clipped outside clip rect");

        // Glowing Aero title text draws both bright halo and dark foreground pixels.
        let mut glow_fb = vec![0xFF18_3858u32; (160 * 48) as usize];
        let mut gcanvas = Canvas::from_tight(&mut glow_fb, 160, 48);
        let (tw, th) = gcanvas.draw_text_glow(
            &font,
            16,
            12,
            12,
            "Aero",
            0xFF0A_121C,
            0xF0FF_FFFF,
        );
        assert!(tw > 0 && th > 0);
        let brightened = glow_fb.iter().filter(|&&px| red_of(px) > 0x40).count();
        let darkened = glow_fb.iter().filter(|&&px| blue_of(px) < 0x30).count();
        assert!(brightened > 10, "expected bright Aero text halo pixels, got {brightened}");
        assert!(darkened > 10, "expected crisp dark text foreground pixels, got {darkened}");

        // Blit ARGB test
        let sprite = [0xFFFF_FFFFu32, 0x80FF_0000, 0x0000_0000, 0xFF00_FF00];
        let mut bfb = vec![0xFF00_0000u32; 16 * 16];
        let mut bcan = Canvas::from_tight(&mut bfb, 16, 16);
        bcan.blit_argb(2, 2, &sprite, 2, 2, 2);
        assert_eq!(bcan.get_pixel(2, 2), 0xFFFF_FFFF);
        assert_eq!(bcan.get_pixel(3, 2), 0xFF80_0000);
        assert_eq!(bcan.get_pixel(2, 3), 0xFF00_0000);
        assert_eq!(bcan.get_pixel(3, 3), 0xFF00_FF00);
    }

    // ------------------------------------------------------------------------
    // Real-Time Frosted Glass Blur & Aero Glass Panel
    // ------------------------------------------------------------------------

    #[test]
    fn frosted_blur_smooths_edges_and_preserves_uniform_color() {
        // 1. Uniform surface must not drift under 2-pass blur.
        let w = 64u32;
        let h = 48u32;
        let uniform = 0xFF42_87C5u32;
        let mut fb = vec![uniform; (w * h) as usize];
        let mut canvas = Canvas::from_tight(&mut fb, w, h);
        blur_rect_box2(&mut canvas, Rect::new(4, 4, 56, 40), 7);
        assert!(fb.iter().all(|&px| px == uniform), "uniform color drifted during blur");

        // 2. Hard black/white step edge blurs smoothly into intermediate grays.
        let mut step_fb = vec![0xFF00_0000u32; (w * h) as usize];
        for y in 0..h as usize {
            for x in (w as usize / 2)..w as usize {
                step_fb[y * w as usize + x] = 0xFFFF_FFFF;
            }
        }
        let mut scanvas = Canvas::from_tight(&mut step_fb, w, h);
        blur_rect_box2(&mut scanvas, Rect::new(8, 8, 48, 32), 6);

        let mid_y = (h / 2) as usize;
        let left_mid = red_of(step_fb[mid_y * w as usize + 28]);
        let center_mid = red_of(step_fb[mid_y * w as usize + 32]);
        let right_mid = red_of(step_fb[mid_y * w as usize + 36]);
        assert!(left_mid > 0 && left_mid < 255, "expected smooth blurred pixel on left of seam: {left_mid}");
        assert!(center_mid > left_mid && center_mid < right_mid, "expected monotonic blur transition: {left_mid} < {center_mid} < {right_mid}");
        assert!(right_mid > 0 && right_mid < 255, "expected smooth blurred pixel on right of seam: {right_mid}");
    }

    #[test]
    fn aero_glass_panel_renders_all_themes_and_edge_bounds_safely() {
        let w = 320u32;
        let h = 200u32;
        let mut base = vec![0u32; (w * h) as usize];
        render_aurora_wallpaper(&mut base, w, h, AeroThemeColor::Sky);

        for theme in AeroThemeColor::ALL {
            let mut fb = base.clone();
            let mut canvas = Canvas::from_tight(&mut fb, w, h);
            let panel = Rect::new(40, 24, 220, 140);
            draw_aero_glass_panel(&mut canvas, panel, 8, theme, 7, 176);

            // Glass panel must visibly transform pixels beneath it without zeroing alpha.
            let mut changed = 0usize;
            {
                let px = canvas.pixels();
                for y in panel.y..panel.bottom() {
                    for x in panel.x..panel.right() {
                        let idx = (y as usize) * (w as usize) + (x as usize);
                        assert_eq!(alpha_of(px[idx]), 0xFF);
                        if px[idx] != base[idx] {
                            changed += 1;
                        }
                    }
                }
            }
            assert!(changed > 20_000, "glass panel for {:?} barely changed backdrop ({changed})", theme);

            // Out-of-bounds / partially offscreen / degenerate panels must never panic.
            draw_aero_glass_panel(&mut canvas, Rect::new(-50, -30, 120, 90), 8, theme, 6, 160);
            draw_aero_glass_panel(&mut canvas, Rect::new(280, 160, 120, 90), 8, theme, 6, 160);
            draw_aero_glass_panel(&mut canvas, Rect::EMPTY, 8, theme, 6, 160);
            draw_aero_glass_panel(&mut canvas, Rect::new(10, 10, 2, 2), 10, theme, 12, 160);
        }
    }

    #[test]
    fn aero_widgets_window_controls_and_progress_animation() {
        let w = 480u32;
        let h = 320u32;
        let mut fb = vec![0u32; (w * h) as usize];
        render_aurora_wallpaper(&mut fb, w, h, AeroThemeColor::Aurora);
        let font = FontRenderer::fallback();

        let mut canvas = Canvas::from_tight(&mut fb, w, h);
        let win_rect = Rect::new(30, 20, 420, 270);
        let client = draw_aero_window(
            &mut canvas,
            "Astralis Control Panel",
            win_rect,
            true,
            false,
            CaptionButton::Close,
            AeroThemeColor::Sky,
            6,
            176,
            &font,
        );
        assert_eq!(
            client,
            Rect::new(
                win_rect.x + AERO_BORDER_WIDTH as i32,
                win_rect.y + AERO_TITLEBAR_HEIGHT as i32,
                win_rect.w - AERO_BORDER_WIDTH * 2,
                win_rect.h - AERO_TITLEBAR_HEIGHT - AERO_BORDER_WIDTH,
            )
        );

        // Verify signature glowing ruby-red Close button has strong red luminance.
        let btns = window_caption_rects(win_rect, false);
        let close_px = canvas.get_pixel(btns.close.x + 6, btns.close.y + 4);
        assert!(
            red_of(close_px) > green_of(close_px) + 40 && red_of(close_px) > blue_of(close_px) + 40,
            "expected ruby-red close button pixel, got 0x{close_px:08X}"
        );

        // Render every widget inside the client area.
        let card = draw_aero_panel_card(&mut canvas, client.inset(8, 8), Some("Aero Settings"), &font);
        assert!(!card.is_empty());
        draw_aero_tab(&mut canvas, Rect::new(card.x, card.y, 90, 24), "Aero", true, false, &font);
        draw_aero_tab(&mut canvas, Rect::new(card.x + 92, card.y, 90, 24), "Update", false, true, &font);
        draw_aero_button(&mut canvas, Rect::new(card.x, card.y + 30, 96, 26), "Apply", true, false, false, false, &font);
        draw_aero_button(&mut canvas, Rect::new(card.x + 104, card.y + 30, 96, 26), "Cancel", false, true, false, false, &font);
        draw_aero_checkbox(&mut canvas, Rect::new(card.x, card.y + 64, 180, 20), "Enable Blur", true, true, &font);
        draw_aero_text_input(&mut canvas, Rect::new(card.x, card.y + 90, 220, 26), "Astralis", Some('한'), "Search...", true, true, &font);
        draw_aero_list_row(&mut canvas, Rect::new(card.x, card.y + 122, 220, 24), "Sky", Some("Default"), true, false, &font);
        draw_aero_slider(&mut canvas, Rect::new(card.x, card.y + 150, 180, 20), 65, true, false, 0xFF33_99FF);
        draw_aero_start_orb(&mut canvas, 24, 296, 18, true, false, AeroThemeColor::Sky);
        draw_aero_badge(&mut canvas, Rect::new(380, 290, 32, 20), "EN", 0xFF28_74B8, 0xFFFF_FFFF, &font);
        draw_aero_separator(&mut canvas, card.x, card.y + 174, 180, false);
        draw_aero_cursor(&mut canvas, 120, 80);

        // Verify progress bar traveling specular animation produces distinct frames across ticks.
        let mut p1 = vec![0xFFF4_F7FBu32; 220 * 32];
        let mut p2 = p1.clone();
        {
            let mut c1 = Canvas::from_tight(&mut p1, 220, 32);
            draw_aero_progress_bar(&mut c1, Rect::new(10, 6, 200, 18), 75, 10);
            let mut c2 = Canvas::from_tight(&mut p2, 220, 32);
            draw_aero_progress_bar(&mut c2, Rect::new(10, 6, 200, 18), 75, 40);
        }
        assert_ne!(p1, p2, "progress bar specular highlight should animate with anim_tick");
        // Emerald green channel dominates in filled area
        let bar_px = p1[15 * 220 + 60];
        assert!(green_of(bar_px) > red_of(bar_px) && green_of(bar_px) > blue_of(bar_px));
    }

    // ------------------------------------------------------------------------
    // Procedural Aurora Wallpaper
    // ------------------------------------------------------------------------

    #[test]
    fn procedural_aurora_wallpaper_renders_1280x800_and_1024x768() {
        for &(w, h) in &[(1280u32, 800u32), (1024u32, 768u32)] {
            let mut buf = vec![0u32; (w * h) as usize];
            render_aurora_wallpaper(&mut buf, w, h, AeroThemeColor::Sky);

            // Every pixel must be fully opaque and contain rich tonal variation across the sky + aurora.
            assert!(buf.iter().all(|&px| alpha_of(px) == 0xFF));
            let top_left = buf[4 * w as usize + 4];
            let mid = buf[(h as usize / 2) * w as usize + (w as usize / 2)];
            let bot_right = buf[(h as usize - 10) * w as usize + (w as usize - 10)];
            assert_ne!(top_left, mid);
            assert_ne!(mid, bot_right);

            // Luminous aurora cyan-teal should brighten mid-canvas relative to dark zenith corners.
            let top_lum = red_of(top_left) as u32 + green_of(top_left) as u32 + blue_of(top_left) as u32;
            let max_lum = buf
                .iter()
                .step_by(31)
                .map(|&p| red_of(p) as u32 + green_of(p) as u32 + blue_of(p) as u32)
                .max()
                .unwrap_or(0);
            assert!(max_lum > top_lum + 120, "expected luminous aurora curtains over dark sky");
        }

        // Edge cases must not panic.
        let mut tiny = [0u32; 4];
        render_aurora_wallpaper(&mut tiny, 0, 0, AeroThemeColor::Aurora);
        render_aurora_wallpaper(&mut tiny, 1, 1, AeroThemeColor::Ruby);
        assert_eq!(alpha_of(tiny[0]), 0xFF);
    }

    // ------------------------------------------------------------------------
    // WindowManager, Aero Snap, Caption Actions & DamageTracker
    // ------------------------------------------------------------------------

    #[test]
    fn window_manager_focus_drag_snap_caption_and_damage() {
        let mut wm = WindowManager::new(1280, 800, 40);
        assert_eq!(wm.work_area(), Rect::new(0, 0, 1280, 760));
        // Clear initial full dirty
        let initial = wm.damage_mut().take_dirty();
        assert_eq!(initial, vec![Rect::new(0, 0, 1280, 800)]);
        assert!(!wm.damage().is_dirty());

        let w1 = wm.create_window("explorer", "파일 탐색기", Rect::new(100, 100, 500, 360));
        let w2 = wm.create_window("notepad", "메모장", Rect::new(200, 140, 460, 320));
        assert_eq!(wm.focused_id(), Some(w2));
        assert_eq!(wm.windows().last().unwrap().id, w2);

        // Clicking visible region of w1 raises & focuses w1.
        let ev = wm.on_mouse_down(120, 200, true, false);
        assert!(matches!(ev, WmEvent::ClientClick { id, .. } if id == w1));
        assert_eq!(wm.focused_id(), Some(w1));
        assert_eq!(wm.windows().last().unwrap().id, w1);
        wm.on_mouse_up(120, 200, true);

        // Drag w1 by titlebar toward left edge -> Aero Snap Left preview appears, snaps on release!
        let _ = wm.on_mouse_down(200, 112, true, false);
        let moved = wm.on_mouse_move(6, 220);
        assert!(matches!(moved, WmEvent::Moved(id, _) if id == w1));
        assert_eq!(wm.snap_preview_target(), SnapTarget::Left);
        assert_eq!(wm.snap_preview_rect(), Some(Rect::new(0, 0, 640, 760)));

        let snapped = wm.on_mouse_up(6, 220, true);
        assert_eq!(snapped, WmEvent::Snapped(w1, SnapTarget::Left));
        assert_eq!(wm.snap_preview_rect(), None);
        assert_eq!(wm.window(w1).unwrap().state, WindowState::SnappedLeft);
        assert_eq!(wm.window(w1).unwrap().rect, Rect::new(0, 0, 640, 760));

        // Drag snapped w1 away -> restores normal size; drag to right edge -> SnappedRight!
        let _ = wm.on_mouse_down(200, 12, true, false);
        let _ = wm.on_mouse_move(1274, 300);
        assert_eq!(wm.snap_preview_target(), SnapTarget::Right);
        let snapped_r = wm.on_mouse_up(1274, 300, true);
        assert_eq!(snapped_r, WmEvent::Snapped(w1, SnapTarget::Right));
        assert_eq!(wm.window(w1).unwrap().state, WindowState::SnappedRight);
        assert_eq!(wm.window(w1).unwrap().rect, Rect::new(640, 0, 640, 760));

        // Drag to top edge -> Maximize snap!
        let _ = wm.on_mouse_down(800, 12, true, false);
        let _ = wm.on_mouse_move(640, 4);
        assert_eq!(wm.snap_preview_target(), SnapTarget::Maximize);
        let snapped_top = wm.on_mouse_up(640, 4, true);
        assert_eq!(snapped_top, WmEvent::Snapped(w1, SnapTarget::Maximize));
        assert_eq!(wm.window(w1).unwrap().state, WindowState::Maximized);
        assert_eq!(wm.window(w1).unwrap().rect, Rect::new(0, 0, 1280, 760));

        // Click Maximize caption button on maximized w1 -> restores back to Normal!
        let btns = wm.window(w1).unwrap().caption_rects();
        let max_cx = btns.maximize.x + 10;
        let max_cy = btns.maximize.y + 8;
        wm.on_mouse_move(max_cx, max_cy);
        assert_eq!(wm.window(w1).unwrap().hover_btn, CaptionButton::Maximize);
        wm.on_mouse_down(max_cx, max_cy, true, false);
        assert_eq!(wm.on_mouse_up(max_cx, max_cy, true), WmEvent::Restored(w1));
        assert_eq!(wm.window(w1).unwrap().state, WindowState::Normal);

        // Click Minimize caption button on w1 -> minimizes w1 and shifts focus back to w2!
        let btns = wm.window(w1).unwrap().caption_rects();
        let min_cx = btns.minimize.x + 10;
        let min_cy = btns.minimize.y + 8;
        wm.on_mouse_down(min_cx, min_cy, true, false);
        assert_eq!(wm.on_mouse_up(min_cx, min_cy, true), WmEvent::Minimized(w1));
        assert_eq!(wm.window(w1).unwrap().state, WindowState::Minimized);
        assert_eq!(wm.focused_id(), Some(w2));

        // Click Close caption button on w2 -> closes w2!
        let btns2 = wm.window(w2).unwrap().caption_rects();
        let close_cx = btns2.close.x + 15;
        let close_cy = btns2.close.y + 8;
        wm.on_mouse_down(close_cx, close_cy, true, false);
        assert_eq!(wm.on_mouse_up(close_cx, close_cy, true), WmEvent::Closed(w2));
        assert!(wm.window(w2).is_none());

        // DamageTracker union/clipping/coalescing checks
        let mut dmg = DamageTracker::new(800, 600);
        dmg.clear();
        dmg.mark_dirty(Rect::new(-20, -10, 50, 40)); // clipped to (0,0,30,30)
        dmg.mark_dirty(Rect::new(30, 0, 20, 30)); // touches previous -> merges into (0,0,50,30)
        dmg.mark_dirty(Rect::new(400, 400, 40, 40)); // disjoint
        let list = dmg.take_dirty();
        assert_eq!(list.len(), 2);
        assert!(list.contains(&Rect::new(0, 0, 50, 30)));
        assert!(list.contains(&Rect::new(400, 400, 40, 40)));
        assert!(!dmg.is_dirty());

        // Exceeding MAX_DIRTY_RECTS (16) on the 17th rect collapses cleanly into a single union.
        for i in 0..17 {
            dmg.mark_dirty(Rect::new(i * 30, 10, 10, 10));
        }
        let collapsed = dmg.take_dirty();
        assert_eq!(collapsed.len(), 1);
        assert_eq!(collapsed[0], Rect::new(0, 10, 490, 10));
    }

    #[test]
    fn aero_dwm_compositor_facade_and_korean_atlas_titlebar() {
        let mut dwm = AeroDWM::new(400, 280, 32, AeroThemeColor::Sky);
        let id = dwm
            .wm
            .create_window("term", "한", Rect::new(20, 16, 280, 180));
        dwm.set_theme(AeroThemeColor::Emerald);
        dwm.set_blur_radius(6);
        dwm.set_glass_opacity(170);

        // Build a synthetic FontAtlas containing Korean '한' glyph to test real atlas glow rendering.
        let mut builder = astralis_font::AfntBuilder::new(astralis_font::AlphaFormat::A8);
        builder.add_face(astralis_font::FaceInput {
            size_px: 14,
            ascender: 12,
            descender: -3,
            line_height: 16,
            default_advance: 10,
            glyphs: vec![astralis_font::GlyphInput {
                codepoint: '한' as u32,
                width: 4,
                height: 4,
                bearing_x: 1,
                bearing_y: 10,
                advance: 13,
                alpha_u8: vec![
                    255, 255, 255, 255, //
                    255, 128, 128, 255, //
                    255, 255, 255, 255, //
                    0, 255, 255, 0,
                ],
            }],
        });
        let atlas_bytes = builder.encode();
        let font = FontRenderer::from_bytes_or_fallback(&atlas_bytes);
        assert!(font.has_atlas());

        let mut fb = vec![0u32; 400 * 280];
        let mut canvas = Canvas::from_tight(&mut fb, 400, 280);
        let bounds = canvas.bounds();
        dwm.blit_wallpaper(&mut canvas, bounds);
        let win = dwm.wm.window(id).unwrap().clone();
        let client = dwm.compose_window_frame(&mut canvas, &win, &font);
        assert!(!client.is_empty());

        // Drag to left edge and render translucent Aero Snap preview onto canvas.
        dwm.wm.on_mouse_down(win.rect.x + 30, win.rect.y + 10, true, false);
        dwm.wm.on_mouse_move(4, 90);
        assert!(dwm.wm.snap_preview_rect().is_some());
        dwm.compose_snap_preview(&mut canvas);
        dwm.wm.on_mouse_up(4, 90, true);
        assert_eq!(dwm.wm.window(id).unwrap().state, WindowState::SnappedLeft);

        // Resize test via bottom-right corner grip on a normal window.
        let id2 = dwm.wm.create_window("calc", "계산기", Rect::new(40, 20, 240, 160));
        let orig = dwm.wm.window(id2).unwrap().rect;
        let hit = dwm.wm.hit_test(orig.right() - 2, orig.bottom() - 2);
        assert_eq!(hit, WindowHit::Resize(id2, ResizeEdge::BottomRight));
        dwm.wm.on_mouse_down(orig.right() - 2, orig.bottom() - 2, true, false);
        let res = dwm.wm.on_mouse_move(orig.right() + 28, orig.bottom() + 18);
        assert!(matches!(res, WmEvent::Resized(rid, r) if rid == id2 && r.w > orig.w && r.h > orig.h));
        // Trying to shrink below min_size clamps cleanly.
        dwm.wm.on_mouse_move(orig.x + 10, orig.y + 10);
        let clamped = dwm.wm.window(id2).unwrap().rect;
        assert_eq!((clamped.w, clamped.h), (240, 160));
        dwm.wm.on_mouse_up(orig.x + 10, orig.y + 10, true);

        assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
    }

    // ------------------------------------------------------------------------
    // Korean 2-Beolsik Hangul IME
    // ------------------------------------------------------------------------

    #[test]
    fn korean_2beolsik_ime_words_compounds_shift_and_backspace() {
        let mut ime = HangulIme::new();

        // "아스트랄리스"
        assert_eq!(ime.feed_str("dktmxmfkffltm"), "아스트랄리스");
        // "한글"
        assert_eq!(ime.feed_str("gksrmf"), "한글");
        // Compound codas: "닭", "값"
        assert_eq!(ime.feed_str("ekfr"), "닭");
        assert_eq!(ime.feed_str("rkqt"), "값");
        // Compound coda splitting when followed by a vowel: "닭" + ㅏ -> "달가", "값" + ㅣ -> "갑시"
        assert_eq!(ime.feed_str("ekfrk"), "달가");
        assert_eq!(ime.feed_str("rkqtl"), "갑시");
        // Compound vowel: "의" and all 7 compound vowels ㅘㅙㅚㅝㅞㅟㅢ
        assert_eq!(ime.feed_str("dml"), "의");
        assert_eq!(ime.feed_str("dhkdhodhl"), "와왜외");
        assert_eq!(ime.feed_str("dnjdnpdnl"), "워웨위");

        // All 11 compound final consonants: ㄳ ㄵ ㄶ ㄺ ㄻ ㄼ ㄽ ㄾ ㄿ ㅀ ㅄ
        let compound_codas = [
            ("dkrt", "앇"), // ㄱ+ㅅ = ㄳ
            ("dksw", "앉"), // ㄴ+ㅈ = ㄵ
            ("dksg", "않"), // ㄴ+ㅎ = ㄶ
            ("ekfr", "닭"), // ㄹ+ㄱ = ㄺ
            ("tkfa", "삶"), // ㄹ+ㅁ = ㄻ
            ("dkfq", "앏"), // ㄹ+ㅂ = ㄼ
            ("dkft", "앐"), // ㄹ+ㅅ = ㄽ
            ("gkfx", "핥"), // ㄹ+ㅌ = ㄾ
            ("dmfv", "읊"), // ㄹ+ㅍ = ㄿ
            ("dkfg", "앓"), // ㄹ+ㅎ = ㅀ
            ("rkqt", "값"), // ㅂ+ㅅ = ㅄ
        ];
        for (keys, expected) in compound_codas {
            assert_eq!(ime.feed_str(keys), expected, "failed compound coda keys={keys}");
        }

        // Shift consonants & shifted vowels (ㅃㅉㄸㄲㅆㅒㅖ) + non-coda double consonant split
        assert_eq!(ime.feed_str("QkWkEkRkTkdOdP"), "빠짜따까싸얘예");
        assert_eq!(ime.feed_str("dkQk djWjek"), "아빠 어쩌다");

        // Step-by-step Backspace decomposition on '닭' (ㄷ + ㅏ + ㄹ + ㄱ)
        assert_eq!(ime.process_char('e').committed, "");
        assert_eq!(ime.composing_char(), Some('ㄷ'));
        assert_eq!(ime.process_char('k').committed, "");
        assert_eq!(ime.composing_char(), Some('다'));
        assert_eq!(ime.process_char('f').committed, "");
        assert_eq!(ime.composing_char(), Some('달'));
        assert_eq!(ime.process_char('r').committed, "");
        assert_eq!(ime.composing_char(), Some('닭'));

        assert!(!ime.process_backspace().delete_backward);
        assert_eq!(ime.composing_char(), Some('달'));
        assert!(!ime.process_backspace().delete_backward);
        assert_eq!(ime.composing_char(), Some('다'));
        assert!(!ime.process_backspace().delete_backward);
        assert_eq!(ime.composing_char(), Some('ㄷ'));
        assert!(!ime.process_backspace().delete_backward);
        assert_eq!(ime.composing_char(), None);
        // Backspace on empty state forwards delete_backward = true!
        assert!(ime.process_backspace().delete_backward);

        // Step-by-step Backspace decomposition on compound vowel '의' (ㅇ + ㅡ + ㅣ)
        ime.process_char('d');
        ime.process_char('m');
        ime.process_char('l');
        assert_eq!(ime.composing_char(), Some('의'));
        ime.process_backspace();
        assert_eq!(ime.composing_char(), Some('으'));
        ime.process_backspace();
        assert_eq!(ime.composing_char(), Some('ㅇ'));
        ime.process_backspace();
        assert_eq!(ime.composing_char(), None);

        // Mode toggle (Hangul <-> English) flushes active syllable cleanly.
        ime.process_char('g');
        ime.process_char('k');
        assert_eq!(ime.composing_char(), Some('하'));
        let toggle_out = ime.process_key(KeyCode::HangulToggle, None, Modifiers::default());
        assert_eq!(toggle_out.committed, "하");
        assert_eq!(ime.mode(), ImeMode::English);
        assert_eq!(ime.feed_str("Astralis"), "Astralis");
        ime.toggle_mode();
        assert_eq!(ime.mode(), ImeMode::Hangul);
    }

    // ------------------------------------------------------------------------
    // Bilingual i18n Completeness
    // ------------------------------------------------------------------------

    #[test]
    fn i18n_all_keys_non_empty_in_korean_and_english() {
        assert!(TextKey::ALL.len() >= 100);
        let mut seen: Vec<TextKey> = Vec::new();
        for &key in TextKey::ALL {
            assert!(!seen.contains(&key), "duplicate TextKey in TextKey::ALL: {:?}", key);
            seen.push(key);

            let ko = tr(Language::Korean, key);
            let en = tr(Language::English, key);
            assert!(!ko.trim().is_empty(), "empty Korean translation for {:?}", key);
            assert!(!en.trim().is_empty(), "empty English translation for {:?}", key);
        }

        // Spot check iconic Korean & English strings
        assert_eq!(tr(Language::Korean, TextKey::AppExplorerTitle), "파일 탐색기");
        assert_eq!(tr(Language::English, TextKey::AppExplorerTitle), "File Explorer");
        assert_eq!(tr(Language::Korean, TextKey::PowerShutDown), "시스템 종료");
        assert_eq!(tr(Language::English, TextKey::PowerShutDown), "Shut Down");
    }
}
