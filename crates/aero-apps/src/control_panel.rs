//! Windows 7 Aero Control Panel & Astralis A/B Auto-Update (`ControlPanelApp` — 제어판).
//!
//! 4 Aero Tabs:
//! 1. **Personalization (`개인 설정`)**: 6 glossy Aero Glass color swatches, Blur Radius slider (`0..14`), Glass Opacity slider (`80..240`).
//! 2. **Display & Language (`디스플레이 및 언어`)**: Screen resolution picker + Apply button, instant live Korean/English language buttons.
//! 3. **Auto Update (`자동 업데이트` — Astralis Update)**: Authentic Windows 7 Update shield banner,
//!    OS version, Firmware (`UEFI`/`BIOS`), Active A/B Boot Slot (`SLOT_A`/`SLOT_B`), Ed25519 + SHA-256 verification badge,
//!    Check for Updates, Apply Local `.aupd` Package, and Install & Reboot buttons.
//! 4. **About (`시스템 정보`)**: Astralis OS emblem, live hardware summary, and Reboot/Shutdown actions.

use alloc::format;
use alloc::string::{String, ToString};

use aero_wm::{
    draw_aero_badge, draw_aero_button, draw_aero_list_row, draw_aero_panel_card,
    draw_aero_progress_bar, draw_aero_separator, draw_aero_slider, draw_aero_start_orb,
    draw_aero_tab, lighten, tr, AeroPalette, Canvas, Rect, TextKey,
};
use astralis_abi::{AeroThemeColor, InputEvent, Language, UpdateStatus};
use astralis_font::FontRenderer;
use astralis_updater::{SlotPayloadKind, ASTRALIS_UPDATE_PUBKEY};

use crate::util::{draw_update_shield, format_bytes, format_slot_label};
use crate::{AppAction, AppContext};

/// Default offline `.aupd` package path staged by the installer.
pub const DEFAULT_OFFLINE_AUPD_PATH: &str = "/updates/astralis-1.0.1.aupd";

const DEFAULT_RESOLUTIONS: [(u32, u32); 4] = [
    (1024, 768),
    (1280, 720),
    (1280, 800),
    (1440, 900),
];

/// Active tab within [`ControlPanelApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlPanelTab {
    #[default]
    Personalization,
    DisplayLanguage,
    AutoUpdate,
    About,
}

const CP_TABS: [ControlPanelTab; 4] = [
    ControlPanelTab::Personalization,
    ControlPanelTab::DisplayLanguage,
    ControlPanelTab::AutoUpdate,
    ControlPanelTab::About,
];

impl ControlPanelTab {
    fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Personalization, Language::Korean) => "개인 설정",
            (Self::Personalization, Language::English) => "Personalization",
            (Self::DisplayLanguage, Language::Korean) => "디스플레이 및 언어",
            (Self::DisplayLanguage, Language::English) => "Display & Language",
            (Self::AutoUpdate, Language::Korean) => "자동 업데이트",
            (Self::AutoUpdate, Language::English) => "Auto Update",
            (Self::About, _) => tr(lang, TextKey::CtrlTabAbout),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DragSlider {
    #[default]
    None,
    Blur,
    Opacity,
}

/// Windows 7 Aero Control Panel & Signed A/B Auto-Update UI.
#[derive(Debug, Clone)]
pub struct ControlPanelApp {
    active_tab: ControlPanelTab,
    selected_res_idx: usize,
    res_synced: bool,
    dragging: DragSlider,
    hover_tab: Option<usize>,
    hover_swatch: Option<usize>,
    hover_blur: bool,
    hover_opacity: bool,
    hover_res: Option<usize>,
    hover_apply_res: bool,
    hover_lang_ko: bool,
    hover_lang_en: bool,
    hover_upd_check: bool,
    hover_upd_local: bool,
    hover_upd_install: bool,
    hover_reboot: bool,
    hover_shutdown: bool,
    prev_left: bool,
}

impl Default for ControlPanelApp {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlPanelApp {
    /// Creates a Control Panel opening on the Personalization tab.
    pub fn new() -> Self {
        Self::with_tab(ControlPanelTab::Personalization)
    }

    /// Creates a Control Panel opening directly to the Auto Update (`Astralis Update`) tab.
    pub fn new_auto_update() -> Self {
        Self::with_tab(ControlPanelTab::AutoUpdate)
    }

    pub fn with_tab(tab: ControlPanelTab) -> Self {
        Self {
            active_tab: tab,
            selected_res_idx: 2, // 1280x800 default
            res_synced: false,
            dragging: DragSlider::None,
            hover_tab: None,
            hover_swatch: None,
            hover_blur: false,
            hover_opacity: false,
            hover_res: None,
            hover_apply_res: false,
            hover_lang_ko: false,
            hover_lang_en: false,
            hover_upd_check: false,
            hover_upd_local: false,
            hover_upd_install: false,
            hover_reboot: false,
            hover_shutdown: false,
            prev_left: false,
        }
    }

    pub const fn active_tab(&self) -> ControlPanelTab {
        self.active_tab
    }

    pub fn set_tab(&mut self, tab: ControlPanelTab) {
        self.active_tab = tab;
    }

    fn resolutions<'a>(ctx: &'a AppContext<'_>) -> &'a [(u32, u32)] {
        if ctx.available_resolutions.is_empty() {
            &DEFAULT_RESOLUTIONS
        } else {
            ctx.available_resolutions
        }
    }

    fn sync_resolution_selection(&mut self, ctx: &AppContext<'_>) {
        if !self.res_synced {
            self.res_synced = true;
            let list = Self::resolutions(ctx);
            if let Some(idx) = list.iter().position(|&r| r == ctx.resolution) {
                self.selected_res_idx = idx;
            } else if self.selected_res_idx >= list.len() {
                self.selected_res_idx = 0;
            }
        }
    }

    fn compute_layout(rect: Rect) -> CpLayout {
        let tab_bar_h = 32u32;
        let tab_bar = Rect::new(rect.x, rect.y, rect.w, tab_bar_h.min(rect.h));
        let page = Rect::new(rect.x, tab_bar.bottom(), rect.w, rect.h.saturating_sub(tab_bar_h));

        let mut tab_rects = [Rect::EMPTY; 4];
        let tw = (rect.w.saturating_sub(28) / 4).clamp(80, 175);
        for (i, slot) in tab_rects.iter_mut().enumerate() {
            *slot = Rect::new(rect.x + 8 + (i as u32 * (tw + 4)) as i32, rect.y + 4, tw, 28);
        }

        let inner = page.inset(12, 10);

        // Personalization layout
        let swatch_card = Rect::new(inner.x, inner.y, inner.w, 132u32.min(inner.h));
        let mut swatches = [Rect::EMPTY; 6];
        let sw_gap = 8u32;
        let sw_inner_w = swatch_card.w.saturating_sub(24);
        let sw_w = (sw_inner_w.saturating_sub(sw_gap * 5)) / 6;
        for (i, s) in swatches.iter_mut().enumerate() {
            *s = Rect::new(
                swatch_card.x + 12 + (i as u32 * (sw_w + sw_gap)) as i32,
                swatch_card.y + 42,
                sw_w,
                72,
            );
        }
        let slider_card = Rect::new(
            inner.x,
            swatch_card.bottom() + 10,
            inner.w,
            inner.h.saturating_sub(swatch_card.h + 10),
        );
        let blur_slider = Rect::new(slider_card.x + 16, slider_card.y + 62, slider_card.w.saturating_sub(140), 22);
        let opacity_slider = Rect::new(slider_card.x + 16, slider_card.y + 122, slider_card.w.saturating_sub(140), 22);

        // Display & Language layout
        let col_gap = 12u32;
        let left_w = (inner.w.saturating_sub(col_gap)) / 2;
        let res_card = Rect::new(inner.x, inner.y, left_w, inner.h);
        let lang_card = Rect::new(res_card.right() + col_gap as i32, inner.y, inner.w.saturating_sub(left_w + col_gap), inner.h);
        let apply_res_btn = Rect::new(res_card.right() - 108, res_card.bottom() - 38, 96, 26);
        let lang_ko_btn = Rect::new(lang_card.x + 16, lang_card.y + 52, lang_card.w.saturating_sub(32), 36);
        let lang_en_btn = Rect::new(lang_card.x + 16, lang_ko_btn.bottom() + 12, lang_card.w.saturating_sub(32), 36);

        // Auto Update layout
        let upd_banner = Rect::new(inner.x, inner.y, inner.w, 108u32.min(inner.h));
        let upd_info = Rect::new(
            inner.x,
            upd_banner.bottom() + 10,
            inner.w,
            inner.h.saturating_sub(upd_banner.h + 56),
        );
        let btn_y = inner.bottom() - 32;
        let btn_gap = 8u32;
        let upd_btn_w = (inner.w.saturating_sub(btn_gap * 2)) / 3;
        let upd_check_btn = Rect::new(inner.x, btn_y, upd_btn_w, 28);
        let upd_local_btn = Rect::new(upd_check_btn.right() + btn_gap as i32, btn_y, upd_btn_w, 28);
        let upd_install_btn = Rect::new(upd_local_btn.right() + btn_gap as i32, btn_y, upd_btn_w, 28);

        // About power buttons
        let reboot_btn = Rect::new(inner.right() - 236, inner.bottom() - 34, 112, 26);
        let shutdown_btn = Rect::new(inner.right() - 116, inner.bottom() - 34, 112, 26);

        CpLayout {
            tab_bar,
            tab_rects,
            page,
            inner,
            swatch_card,
            swatches,
            slider_card,
            blur_slider,
            opacity_slider,
            res_card,
            lang_card,
            apply_res_btn,
            lang_ko_btn,
            lang_en_btn,
            upd_banner,
            upd_info,
            upd_check_btn,
            upd_local_btn,
            upd_install_btn,
            reboot_btn,
            shutdown_btn,
        }
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        font: &FontRenderer<'_>,
        ctx: &mut AppContext<'_>,
        _focused: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        self.sync_resolution_selection(ctx);
        let layout = Self::compute_layout(rect);
        let lang = ctx.language;

        canvas.fill_rect(rect, 0xFFF3_F7FC);

        // Tab strip
        canvas.fill_gradient_v(layout.tab_bar, 0xFFEA_F1F9, 0xFFDB_E5F2);
        draw_aero_separator(canvas, layout.tab_bar.x, layout.tab_bar.bottom() - 1, layout.tab_bar.w, false);

        for (i, tab) in CP_TABS.iter().enumerate() {
            draw_aero_tab(
                canvas,
                layout.tab_rects[i],
                tab.label(lang),
                self.active_tab == *tab,
                self.hover_tab == Some(i),
                font,
            );
        }

        match self.active_tab {
            ControlPanelTab::Personalization => self.render_personalization(canvas, &layout, font, ctx),
            ControlPanelTab::DisplayLanguage => self.render_display_language(canvas, &layout, font, ctx),
            ControlPanelTab::AutoUpdate => self.render_auto_update(canvas, &layout, font, ctx),
            ControlPanelTab::About => self.render_about(canvas, &layout, font, ctx),
        }
    }

    fn render_personalization(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &CpLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let palette = AeroPalette::from_theme(ctx.theme);

        // 1. 6 Glossy Aero Glass Theme Swatches
        let _ = draw_aero_panel_card(canvas, layout.swatch_card, Some(tr(lang, TextKey::CtrlAeroColor)), font);
        for (i, &color) in AeroThemeColor::ALL.iter().enumerate() {
            let sw = layout.swatches[i];
            if sw.is_empty() {
                continue;
            }
            let selected = ctx.theme == color;
            let hovered = self.hover_swatch == Some(i);
            let p = AeroPalette::from_theme(color);

            let tile = Rect::new(sw.x, sw.y, sw.w, 46);
            if selected || hovered {
                canvas.fill_rounded_rect(tile.outset(2, 2), 6, if selected { 0x8033_99FF } else { 0x4838_B4FF });
            }
            // Glossy two-tone glass swatch
            let half = tile.h / 2;
            canvas.fill_rounded_gradient_v_corners(
                Rect::new(tile.x, tile.y, tile.w, half),
                4,
                4,
                0,
                0,
                lighten(p.accent, 110),
                p.accent,
            );
            canvas.fill_rounded_gradient_v_corners(
                Rect::new(tile.x, tile.y + half as i32, tile.w, tile.h - half),
                0,
                0,
                4,
                4,
                p.accent_dark,
                p.accent,
            );
            // Diagonal glossy specular reflection
            canvas.fill_rect_alpha(Rect::new(tile.x + 2, tile.y + 2, tile.w.saturating_sub(4), 3), 0x70FF_FFFF);
            canvas.stroke_rounded_rect(tile, 4, if selected { 0xFF0E_4A8A } else { 0xFF60_7286 });
            canvas.stroke_rounded_rect(tile.inset(1, 1), 3, 0x90FF_FFFF);

            let name = color.name(lang);
            let (nw, _) = font.measure_str(12, name);
            let nx = sw.x + (sw.w as i32 - nw as i32) / 2;
            canvas.draw_text_clipped(
                font,
                12,
                Rect::new(sw.x, tile.bottom() + 4, sw.w, 20),
                nx.max(sw.x),
                tile.bottom() + 6,
                name,
                if selected { 0xFF0E_4A8A } else { 0xFF34_465A },
            );
        }

        // 2. Blur Radius (0..14) & Glass Opacity (80..240) Sliders
        let card_title = match lang {
            Language::Korean => "Aero 글래스 효과 및 투명도",
            Language::English => "Aero Glass Effects & Transparency",
        };
        let _ = draw_aero_panel_card(canvas, layout.slider_card, Some(card_title), font);

        let blur_clamped = ctx.blur_radius.min(14);
        let blur_pct = ((blur_clamped as u32 * 100) / 14).min(100) as u8;
        canvas.draw_text_clipped(
            font,
            13,
            layout.slider_card.inset(14, 10),
            layout.blur_slider.x,
            layout.blur_slider.y - 20,
            tr(lang, TextKey::CtrlAeroBlur),
            0xFF1A_2A3E,
        );
        draw_aero_slider(
            canvas,
            layout.blur_slider,
            blur_pct,
            self.hover_blur,
            self.dragging == DragSlider::Blur,
            palette.accent,
        );
        let blur_val_s = format!("{} px (0..14)", blur_clamped);
        canvas.draw_text_clipped(
            font,
            13,
            layout.slider_card.inset(10, 10),
            layout.blur_slider.right() + 12,
            layout.blur_slider.y + 3,
            &blur_val_s,
            0xFF0E_4A8A,
        );

        let op_clamped = ctx.glass_opacity.clamp(80, 240);
        let op_pct = (((op_clamped as u32 - 80) * 100) / 160).min(100) as u8;
        canvas.draw_text_clipped(
            font,
            13,
            layout.slider_card.inset(14, 10),
            layout.opacity_slider.x,
            layout.opacity_slider.y - 20,
            tr(lang, TextKey::CtrlAeroOpacity),
            0xFF1A_2A3E,
        );
        draw_aero_slider(
            canvas,
            layout.opacity_slider,
            op_pct,
            self.hover_opacity,
            self.dragging == DragSlider::Opacity,
            palette.accent,
        );
        let op_val_s = format!("{} / 240", op_clamped);
        canvas.draw_text_clipped(
            font,
            13,
            layout.slider_card.inset(10, 10),
            layout.opacity_slider.right() + 12,
            layout.opacity_slider.y + 3,
            &op_val_s,
            0xFF0E_4A8A,
        );

        // Live glass tint preview bar at bottom of slider card
        let prev_y = layout.opacity_slider.bottom() + 18;
        if prev_y + 28 < layout.slider_card.bottom() - 8 {
            let preview = Rect::new(
                layout.slider_card.x + 16,
                prev_y,
                layout.slider_card.w.saturating_sub(32),
                28,
            );
            canvas.fill_rounded_gradient_v(preview, 5, lighten(palette.accent, 64), palette.accent_dark);
            canvas.fill_rect_alpha(
                Rect::new(preview.x + 2, preview.y + 2, preview.w.saturating_sub(4), 10),
                0x48FF_FFFF,
            );
            canvas.stroke_rounded_rect(preview, 5, palette.outer_border);
            let prev_txt = match lang {
                Language::Korean => format!(
                    "미리 보기: {} | 블러 {}px | 불투명도 {}",
                    ctx.theme.name(lang),
                    blur_clamped,
                    op_clamped
                ),
                Language::English => format!(
                    "Preview: {} | Blur {}px | Opacity {}",
                    ctx.theme.name(lang),
                    blur_clamped,
                    op_clamped
                ),
            };
            canvas.draw_text_clipped(font, 13, preview.inset(10, 4), preview.x + 10, preview.y + 6, &prev_txt, 0xFFFF_FFFF);
        }
    }

    fn render_display_language(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &CpLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;

        // Left Card: Screen Resolution Selector + Apply
        let res_content = draw_aero_panel_card(canvas, layout.res_card, Some(tr(lang, TextKey::CtrlResolution)), font);
        let cur_lbl = match lang {
            Language::Korean => format!("현재 해상도: {} x {}", ctx.resolution.0, ctx.resolution.1),
            Language::English => format!("Current: {} x {}", ctx.resolution.0, ctx.resolution.1),
        };
        canvas.draw_text_clipped(font, 12, res_content, res_content.x, res_content.y, &cur_lbl, 0xFF42_566C);

        let list = Self::resolutions(ctx);
        let row_start_y = (layout.res_card.y + 64).max(res_content.y + 20);
        for (i, &(w, h)) in list.iter().enumerate() {
            let row = Rect::new(
                res_content.x,
                row_start_y + (i as u32 * 30) as i32,
                res_content.w,
                26,
            );
            if row.bottom() > layout.apply_res_btn.y - 6 {
                break;
            }
            let title = format!("{} x {}", w, h);
            let sub = if (w, h) == ctx.resolution {
                Some(match lang {
                    Language::Korean => "사용 중",
                    Language::English => "Active",
                })
            } else if (w, h) == (1280, 800) {
                Some(match lang {
                    Language::Korean => "권장",
                    Language::English => "Recommended",
                })
            } else {
                None
            };
            draw_aero_list_row(
                canvas,
                row,
                &title,
                sub,
                self.selected_res_idx == i,
                self.hover_res == Some(i),
                font,
            );
        }

        draw_aero_button(
            canvas,
            layout.apply_res_btn,
            tr(lang, TextKey::BtnApply),
            true,
            self.hover_apply_res,
            false,
            false,
            font,
        );

        // Right Card: Live Korean / English Language Switch
        let lang_content = draw_aero_panel_card(
            canvas,
            layout.lang_card,
            Some(tr(lang, TextKey::CtrlLanguageSelect)),
            font,
        );

        let ko_lbl = if lang == Language::Korean {
            "✓ 한국어 (Korean — 현재 사용 중)"
        } else {
            "한국어 (Korean)"
        };
        let en_lbl = if lang == Language::English {
            "✓ English (Active)"
        } else {
            "English"
        };
        draw_aero_button(
            canvas,
            layout.lang_ko_btn,
            ko_lbl,
            lang == Language::Korean,
            self.hover_lang_ko,
            false,
            false,
            font,
        );
        draw_aero_button(
            canvas,
            layout.lang_en_btn,
            en_lbl,
            lang == Language::English,
            self.hover_lang_en,
            false,
            false,
            font,
        );

        let ime_note = tr(lang, TextKey::InstallerKeyboardLayout);
        canvas.draw_text_clipped(
            font,
            12,
            Rect::from_ltrb(
                lang_content.x,
                layout.lang_en_btn.bottom() + 18,
                lang_content.right(),
                lang_content.bottom(),
            ),
            lang_content.x,
            layout.lang_en_btn.bottom() + 18,
            ime_note,
            0xFF4A_5E74,
        );
    }

    fn render_auto_update(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &CpLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let ko = lang == Language::Korean;

        // 1. Authentic Windows 7 Update Status Banner with Shield Icon
        let (banner_top, banner_bot, shield_col, shield_glyph, headline, subline) =
            match ctx.update_status {
                UpdateStatus::Idle => (
                    0xFFE4_F2FF,
                    0xFFCC_E4FA,
                    0xFF28_84D4,
                    'o',
                    tr(lang, TextKey::UpdateTitle).to_string(),
                    tr(lang, TextKey::UpdateStatusIdle).to_string(),
                ),
                UpdateStatus::Checking => (
                    0xFFE4_F2FF,
                    0xFFCC_E4FA,
                    0xFF28_84D4,
                    'o',
                    tr(lang, TextKey::UpdateStatusChecking).to_string(),
                    if ko {
                        String::from("서명된 릴리스 매니페스트 및 로컬 .aupd 패키지를 조회 중...")
                    } else {
                        String::from("Querying signed release manifest and local .aupd packages...")
                    },
                ),
                UpdateStatus::UpToDate { current_version } => (
                    0xFFE2_F8EC,
                    0xFFC6_EED8,
                    0xFF1C_A85E,
                    'v',
                    tr(lang, TextKey::UpdateStatusUpToDate).to_string(),
                    format!("Astralis OS v{} ({})", current_version, format_slot_label(ctx.active_slot)),
                ),
                UpdateStatus::Available(m) => (
                    0xFFFF_F6DC,
                    0xFFFF_E6B2,
                    0xFFE2_9414,
                    '!',
                    format!("{} (v{})", tr(lang, TextKey::UpdateStatusAvailable), m.version),
                    if ko {
                        if m.release_notes_ko.is_empty() {
                            format!("채널: {} | 크기: {}", m.channel, format_bytes(m.package_size))
                        } else {
                            m.release_notes_ko.clone()
                        }
                    } else if m.release_notes_en.is_empty() {
                        format!("Channel: {} | Size: {}", m.channel, format_bytes(m.package_size))
                    } else {
                        m.release_notes_en.clone()
                    },
                ),
                UpdateStatus::Downloading { progress_percent } => (
                    0xFFE4_F2FF,
                    0xFFCC_E4FA,
                    0xFF28_84D4,
                    'o',
                    format!("{} ({}%)", tr(lang, TextKey::UpdateStatusDownloading), progress_percent),
                    if ko {
                        String::from("안전하게 패키지를 수신하고 있습니다...")
                    } else {
                        String::from("Downloading signed update bundle...")
                    },
                ),
                UpdateStatus::Verifying => (
                    0xFFE4_F2FF,
                    0xFFCC_E4FA,
                    0xFF28_84D4,
                    'o',
                    tr(lang, TextKey::UpdateStatusVerifying).to_string(),
                    String::from("Ed25519 + SHA-256"),
                ),
                UpdateStatus::StagingToSlot {
                    target_slot,
                    progress_percent,
                } => (
                    0xFFE4_F2FF,
                    0xFFCC_E4FA,
                    0xFF28_84D4,
                    'o',
                    format!(
                        "{} ({} {}%)",
                        tr(lang, TextKey::UpdateStatusStaging),
                        format_slot_label(*target_slot),
                        progress_percent
                    ),
                    if ko {
                        String::from("비활성 슬롯에 원자적 커널 쓰기 및 BOOT.CFG 갱신 중")
                    } else {
                        String::from("Atomically staging kernel & syncing BOOT.CFG")
                    },
                ),
                UpdateStatus::ReadyToReboot {
                    target_slot,
                    new_version,
                } => (
                    0xFFE2_F8EC,
                    0xFFC6_EED8,
                    0xFF1C_A85E,
                    'v',
                    tr(lang, TextKey::UpdateStatusReady).to_string(),
                    format!("v{} -> {} (Watchdog Rollback Armed)", new_version, format_slot_label(*target_slot)),
                ),
                UpdateStatus::Failed(err) => (
                    0xFFFF_E8EA,
                    0xFFF8_CCD0,
                    0xFFD4_303C,
                    'x',
                    tr(lang, TextKey::UpdateStatusFailed).to_string(),
                    err.clone(),
                ),
            };

        let banner = layout.upd_banner;
        canvas.fill_rounded_gradient_v(banner, 5, banner_top, banner_bot);
        canvas.stroke_rounded_rect(banner, 5, aero_wm::darken(shield_col, 24));
        // Left thick Windows 7 Update color accent bar
        canvas.fill_rounded_rect_corners(Rect::new(banner.x, banner.y, 8, banner.h), 5, 0, 0, 5, shield_col);

        // Shield icon
        let shield_rect = Rect::new(banner.x + 20, banner.y + 18, 34, 38);
        draw_update_shield(canvas, shield_rect, shield_col, shield_glyph);

        let text_x = shield_rect.right() + 14;
        let text_clip = Rect::from_ltrb(text_x, banner.y + 8, banner.right() - 12, banner.bottom() - 8);
        canvas.draw_text_clipped(font, 15, text_clip, text_x, banner.y + 14, &headline, 0xFF0D_2640);
        canvas.draw_text_clipped(font, 12, text_clip, text_x, banner.y + 38, &subline, 0xFF34_4A62);

        // Progress bar inside banner when downloading or staging
        match ctx.update_status {
            UpdateStatus::Downloading { progress_percent }
            | UpdateStatus::StagingToSlot {
                progress_percent, ..
            } => {
                let pbar = Rect::new(text_x, banner.bottom() - 26, (banner.right() - 16 - text_x).max(40) as u32, 14);
                draw_aero_progress_bar(canvas, pbar, *progress_percent, ctx.tick as u32);
            }
            UpdateStatus::Checking | UpdateStatus::Verifying => {
                let pulse_pct = ((ctx.tick * 2) % 100) as u8;
                let pbar = Rect::new(text_x, banner.bottom() - 26, (banner.right() - 16 - text_x).max(40) as u32, 14);
                draw_aero_progress_bar(canvas, pbar, pulse_pct.max(15), ctx.tick as u32);
            }
            _ => {}
        }

        // 2. System Slot & Ed25519 + SHA-256 Verification Info Card
        let info_title = if ko {
            "A/B 원자적 슬롯 및 암호화 서명 상태"
        } else {
            "A/B Atomic Boot Slots & Cryptographic Verification"
        };
        let content = draw_aero_panel_card(canvas, layout.upd_info, Some(info_title), font);

        if !content.is_empty() {
            // Ed25519 + SHA-256 Verification Badge
            let badge_w = 200u32.min(content.w);
            let badge = Rect::new(content.x, content.y, badge_w, 22);
            draw_aero_badge(
                canvas,
                badge,
                if ko {
                    "Ed25519 + SHA-256 서명 검증"
                } else {
                    "Ed25519 + SHA-256 Verified"
                },
                0xFF1A_8A56,
                0xFFFF_FFFF,
                font,
            );

            let pub_fp = format_pubkey_fingerprint(&ASTRALIS_UPDATE_PUBKEY);
            let fp_x = badge.right() + 10;
            if fp_x + 40 < content.right() {
                canvas.draw_text_clipped(
                    font,
                    12,
                    Rect::from_ltrb(fp_x, content.y, content.right(), content.y + 24),
                    fp_x,
                    content.y + 4,
                    &format!("PubKey: {}...", pub_fp),
                    0xFF4C_6078,
                );
            }

            let rows = [
                (
                    tr(lang, TextKey::UpdateCurrentVersion),
                    format!("Astralis OS v{}", ctx.os_version),
                ),
                (
                    if ko { "부팅 펌웨어" } else { "Boot Firmware" },
                    ctx.firmware.as_str().to_string(),
                ),
                (
                    tr(lang, TextKey::UpdateActiveSlot),
                    format!(
                        "{} ({})",
                        format_slot_label(ctx.active_slot),
                        SlotPayloadKind::Kernel.vfs_path(ctx.active_slot)
                    ),
                ),
                (
                    if ko { "오프라인 패키지 경로" } else { "Local Package Path" },
                    String::from(DEFAULT_OFFLINE_AUPD_PATH),
                ),
            ];

            let mut y = badge.bottom() + 12;
            let key_w = 156i32;
            for (k, v) in &rows {
                if y + 18 > content.bottom() {
                    break;
                }
                canvas.draw_text_clipped(font, 12, Rect::new(content.x, y, key_w as u32, 18), content.x, y, k, 0xFF52_667C);
                canvas.draw_text_clipped(
                    font,
                    13,
                    Rect::from_ltrb(content.x + key_w + 6, y, content.right(), y + 20),
                    content.x + key_w + 6,
                    y,
                    v,
                    0xFF12_2438,
                );
                y += 22;
            }
        }

        // 3. Action Buttons: Check for Updates | Apply Local .aupd | Install & Reboot Now
        draw_aero_button(
            canvas,
            layout.upd_check_btn,
            tr(lang, TextKey::UpdateCheckBtn),
            matches!(ctx.update_status, UpdateStatus::Idle | UpdateStatus::UpToDate { .. }),
            self.hover_upd_check,
            false,
            false,
            font,
        );
        draw_aero_button(
            canvas,
            layout.upd_local_btn,
            if ko {
                "로컬 .aupd 패키지 적용"
            } else {
                "Apply Local .aupd"
            },
            false,
            self.hover_upd_local,
            false,
            false,
            font,
        );
        let ready = matches!(ctx.update_status, UpdateStatus::ReadyToReboot { .. });
        let install_lbl = if ready {
            tr(lang, TextKey::BtnRestartNow)
        } else if ko {
            "지금 설치 및 재부팅"
        } else {
            "Install & Reboot Now"
        };
        draw_aero_button(
            canvas,
            layout.upd_install_btn,
            install_lbl,
            ready || matches!(ctx.update_status, UpdateStatus::Available(_)),
            self.hover_upd_install,
            false,
            false,
            font,
        );
    }

    fn render_about(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &CpLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let ko = lang == Language::Korean;
        let card = Rect::new(
            layout.inner.x,
            layout.inner.y,
            layout.inner.w,
            layout.inner.h.saturating_sub(42),
        );
        let content = draw_aero_panel_card(canvas, card, Some(tr(lang, TextKey::CtrlTabAbout)), font);
        if !content.is_empty() {
            // Glowing Astralis Orb emblem
            draw_aero_start_orb(canvas, content.x + 28, content.y + 28, 22, false, true, ctx.theme);

            let hx = content.x + 64;
            canvas.draw_text_clipped(
                font,
                18,
                content,
                hx,
                content.y + 6,
                &format!("Astralis OS {}", ctx.os_version),
                0xFF0E_4A8A,
            );
            canvas.draw_text_clipped(
                font,
                12,
                content,
                hx,
                content.y + 30,
                tr(lang, TextKey::DialogAboutText),
                0xFF42_566C,
            );

            draw_aero_separator(canvas, content.x, content.y + 62, content.w, false);

            let gpu_name = ctx
                .hw
                .gpus
                .first()
                .map(|g| g.model_name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Linear Framebuffer");
            let cpu_name = if ctx.hw.cpu.brand.is_empty() {
                "x86-64 Processor"
            } else {
                &ctx.hw.cpu.brand
            };

            let rows = [
                (if ko { "프로세서" } else { "Processor" }, cpu_name.to_string()),
                (
                    if ko { "설치된 메모리" } else { "Installed RAM" },
                    format_bytes(ctx.hw.memory_stats.total_bytes),
                ),
                (if ko { "디스플레이" } else { "Graphics" }, format!("{} ({}x{})", gpu_name, ctx.resolution.0, ctx.resolution.1)),
                (
                    if ko { "펌웨어 / 슬롯" } else { "Firmware / Slot" },
                    format!("{} / {}", ctx.firmware.as_str(), format_slot_label(ctx.active_slot)),
                ),
                (
                    if ko { "시스템 시각" } else { "System Clock" },
                    format!("{} ({})", ctx.time.format_iso(), ctx.time.format_date(lang)),
                ),
            ];

            let mut y = content.y + 74;
            let key_w = 136i32;
            for (k, v) in &rows {
                if y + 18 > content.bottom() {
                    break;
                }
                canvas.draw_text_clipped(font, 12, Rect::new(content.x, y, key_w as u32, 18), content.x, y, k, 0xFF52_667C);
                canvas.draw_text_clipped(
                    font,
                    13,
                    Rect::from_ltrb(content.x + key_w + 6, y, content.right(), y + 20),
                    content.x + key_w + 6,
                    y,
                    v,
                    0xFF12_2234,
                );
                y += 22;
            }
        }

        draw_aero_button(
            canvas,
            layout.reboot_btn,
            tr(lang, TextKey::PowerRestart),
            false,
            self.hover_reboot,
            false,
            false,
            font,
        );
        draw_aero_button(
            canvas,
            layout.shutdown_btn,
            tr(lang, TextKey::PowerShutDown),
            false,
            self.hover_shutdown,
            false,
            false,
            font,
        );
    }

    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        ctx: &mut AppContext<'_>,
    ) -> AppAction {
        self.sync_resolution_selection(ctx);
        let layout = Self::compute_layout(rect);

        match event {
            InputEvent::MouseMove { x, y, .. } => {
                self.hover_tab = layout.tab_rects.iter().position(|r| r.contains(x, y));
                self.update_hovers(&layout, x, y, ctx);

                if self.active_tab == ControlPanelTab::Personalization {
                    match self.dragging {
                        DragSlider::Blur => {
                            let val = slider_value_in_range(layout.blur_slider, x, 0, 14);
                            return AppAction::SetBlur(val);
                        }
                        DragSlider::Opacity => {
                            let val = slider_value_in_range(layout.opacity_slider, x, 80, 240);
                            return AppAction::SetOpacity(val);
                        }
                        DragSlider::None => {}
                    }
                }
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let left_down = buttons.left && !self.prev_left;
                let left_up = !buttons.left && self.prev_left;
                self.prev_left = buttons.left;
                self.update_hovers(&layout, x, y, ctx);

                if left_up {
                    self.dragging = DragSlider::None;
                }
                if !left_down {
                    return AppAction::None;
                }

                // Tab switching
                if let Some(ti) = layout.tab_rects.iter().position(|r| r.contains(x, y)) {
                    self.active_tab = CP_TABS[ti];
                    self.dragging = DragSlider::None;
                    return AppAction::None;
                }

                match self.active_tab {
                    ControlPanelTab::Personalization => {
                        for (i, sw) in layout.swatches.iter().enumerate() {
                            if sw.contains(x, y) {
                                return AppAction::SetTheme(AeroThemeColor::ALL[i]);
                            }
                        }
                        if layout.blur_slider.outset(4, 4).contains(x, y) {
                            self.dragging = DragSlider::Blur;
                            return AppAction::SetBlur(slider_value_in_range(layout.blur_slider, x, 0, 14));
                        }
                        if layout.opacity_slider.outset(4, 4).contains(x, y) {
                            self.dragging = DragSlider::Opacity;
                            return AppAction::SetOpacity(slider_value_in_range(
                                layout.opacity_slider,
                                x,
                                80,
                                240,
                            ));
                        }
                    }
                    ControlPanelTab::DisplayLanguage => {
                        let res_list = Self::resolutions(ctx);
                        if let Some(idx) = hit_resolution_row(&layout, res_list.len(), x, y) {
                            self.selected_res_idx = idx;
                            return AppAction::None;
                        }
                        if layout.apply_res_btn.contains(x, y) {
                            if let Some(&(w, h)) = res_list.get(self.selected_res_idx) {
                                return AppAction::SetResolution(w, h);
                            }
                        }
                        if layout.lang_ko_btn.contains(x, y) {
                            return AppAction::SetLanguage(Language::Korean);
                        }
                        if layout.lang_en_btn.contains(x, y) {
                            return AppAction::SetLanguage(Language::English);
                        }
                    }
                    ControlPanelTab::AutoUpdate => {
                        if layout.upd_check_btn.contains(x, y) {
                            return AppAction::CheckForUpdates;
                        }
                        if layout.upd_local_btn.contains(x, y) {
                            return AppAction::ApplyUpdate {
                                offline_path: Some(String::from(DEFAULT_OFFLINE_AUPD_PATH)),
                            };
                        }
                        if layout.upd_install_btn.contains(x, y) {
                            if matches!(ctx.update_status, UpdateStatus::ReadyToReboot { .. }) {
                                return AppAction::Reboot;
                            }
                            return AppAction::ApplyUpdate { offline_path: None };
                        }
                    }
                    ControlPanelTab::About => {
                        if layout.reboot_btn.contains(x, y) {
                            return AppAction::Reboot;
                        }
                        if layout.shutdown_btn.contains(x, y) {
                            return AppAction::Shutdown;
                        }
                    }
                }
            }
            _ => {}
        }

        AppAction::None
    }

    fn update_hovers(&mut self, layout: &CpLayout, x: i32, y: i32, ctx: &AppContext<'_>) {
        self.hover_swatch = None;
        self.hover_blur = false;
        self.hover_opacity = false;
        self.hover_res = None;
        self.hover_apply_res = false;
        self.hover_lang_ko = false;
        self.hover_lang_en = false;
        self.hover_upd_check = false;
        self.hover_upd_local = false;
        self.hover_upd_install = false;
        self.hover_reboot = false;
        self.hover_shutdown = false;

        match self.active_tab {
            ControlPanelTab::Personalization => {
                self.hover_swatch = layout.swatches.iter().position(|r| r.contains(x, y));
                self.hover_blur = layout.blur_slider.outset(4, 4).contains(x, y);
                self.hover_opacity = layout.opacity_slider.outset(4, 4).contains(x, y);
            }
            ControlPanelTab::DisplayLanguage => {
                self.hover_res = hit_resolution_row(layout, Self::resolutions(ctx).len(), x, y);
                self.hover_apply_res = layout.apply_res_btn.contains(x, y);
                self.hover_lang_ko = layout.lang_ko_btn.contains(x, y);
                self.hover_lang_en = layout.lang_en_btn.contains(x, y);
            }
            ControlPanelTab::AutoUpdate => {
                self.hover_upd_check = layout.upd_check_btn.contains(x, y);
                self.hover_upd_local = layout.upd_local_btn.contains(x, y);
                self.hover_upd_install = layout.upd_install_btn.contains(x, y);
            }
            ControlPanelTab::About => {
                self.hover_reboot = layout.reboot_btn.contains(x, y);
                self.hover_shutdown = layout.shutdown_btn.contains(x, y);
            }
        }
    }
}

struct CpLayout {
    tab_bar: Rect,
    tab_rects: [Rect; 4],
    #[allow(dead_code)]
    page: Rect,
    inner: Rect,
    swatch_card: Rect,
    swatches: [Rect; 6],
    slider_card: Rect,
    blur_slider: Rect,
    opacity_slider: Rect,
    res_card: Rect,
    lang_card: Rect,
    apply_res_btn: Rect,
    lang_ko_btn: Rect,
    lang_en_btn: Rect,
    upd_banner: Rect,
    upd_info: Rect,
    upd_check_btn: Rect,
    upd_local_btn: Rect,
    upd_install_btn: Rect,
    reboot_btn: Rect,
    shutdown_btn: Rect,
}

fn slider_value_in_range(slider: Rect, mouse_x: i32, min_val: u8, max_val: u8) -> u8 {
    let track_x = slider.x + 6;
    let track_w = slider.w.saturating_sub(12).max(1) as i32;
    let rel = (mouse_x - track_x).clamp(0, track_w) as u32;
    let span = (max_val - min_val) as u32;
    let mapped = (rel * span + (track_w as u32 / 2)) / (track_w as u32);
    min_val.saturating_add(mapped as u8).min(max_val)
}

fn hit_resolution_row(layout: &CpLayout, count: usize, x: i32, y: i32) -> Option<usize> {
    let content_x = layout.res_card.x + 12;
    let content_w = layout.res_card.w.saturating_sub(24);
    let start_y = layout.res_card.y + 64;
    for i in 0..count {
        let row = Rect::new(content_x, start_y + (i as u32 * 30) as i32, content_w, 26);
        if row.bottom() > layout.apply_res_btn.y - 6 {
            break;
        }
        if row.contains(x, y) {
            return Some(i);
        }
    }
    None
}

fn format_pubkey_fingerprint(key: &[u8; 32]) -> String {
    let mut out = String::with_capacity(16);
    for &b in &key[..8] {
        out.push_str(&format!("{:02x}", b));
    }
    out
}
