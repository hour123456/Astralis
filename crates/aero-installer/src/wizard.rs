//! Windows Vista / Windows 7 Aero Glass Style Bare-Metal OS Setup Wizard (`AeroInstaller`).
//!
//! Renders an authentic Aero Setup experience on top of the procedural Astralis Aurora backdrop:
//! - [`InstallerStep::Splash`]: Luminous Astralis orb, `"Astralis OS 1.0"`, animated emerald loading bar.
//! - [`InstallerStep::Language`]: Korean (`한국어`) / English instant toggle & timezone selector.
//! - [`InstallerStep::Welcome`]: Iconic Windows 7 frosted-glass `"지금 설치 (Install Now)"` hero window
//!   with `"라이브 데스크톱 체험 (Try Live Desktop)"` & firmware badge (`UEFI` / `Legacy BIOS`).
//! - [`InstallerStep::License`]: Scrollable MIT / Apache-2.0 license & features card with agreement checkbox.
//! - [`InstallerStep::DiskSelect`]: Detected storage drives with bus badges (`SATA3`/`NVMe`/`IDE`),
//!   SSD/HDD icons, capacity, GPT dual-boot layout preview, and `"포맷 및 설치 (Format & Install)"`.
//! - [`InstallerStep::Installing`]: 6-step animated checklist + glowing emerald Aero progress bar.
//! - [`InstallerStep::Oobe`]: Username (with live Korean 2-Beolsik `HangulIme`), Computer Name,
//!   6 live-previewing Aero Glass theme color swatches, and Auto-Update toggle.
//! - [`InstallerStep::Complete`]: Celebration card with `"지금 다시 시작 (Restart Now)"` & Live fallback.
//! - [`InstallerStep::Error`]: Clear bilingual recovery card with retry & Live Desktop fallback.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use aero_wm::{
    darken, draw_aero_badge, draw_aero_button, draw_aero_checkbox, draw_aero_cursor,
    draw_aero_glass_panel, draw_aero_glass_panel_ex, draw_aero_list_row, draw_aero_panel_card,
    draw_aero_progress_bar, draw_aero_separator, draw_aero_start_orb, draw_aero_text_input,
    draw_aero_window, lighten, tr, with_alpha, window_client_rect, AeroDwm, AeroGlassOptions,
    AeroPalette, Canvas, CaptionButton, HangulIme, ImeMode, Rect, TextKey,
};
use astralis_abi::{
    AeroThemeColor, BootFirmware, InputEvent, KeyCode, Language, StorageBus, StorageDeviceInfo,
};
use astralis_font::FontRenderer;

use crate::engine::{InstallConfig, InstallProgress, InstallReport, InstallStage};

// ============================================================================
// Public Wizard State & Action Enums
// ============================================================================

/// Active step in the Windows Vista/7 Aero Setup Wizard flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallerStep {
    Splash,
    Language,
    Welcome,
    License,
    DiskSelect,
    Installing,
    Oobe,
    Complete,
    Error(String),
}

/// High-level action emitted by [`AeroInstaller::handle_input`] to the kernel orchestration loop.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InstallerAction {
    #[default]
    None,
    EnterLiveDesktop,
    BeginDiskInstall {
        disk_index: usize,
        config: InstallConfig,
    },
    SaveOobeConfig(InstallConfig),
    Reboot,
    Shutdown,
}

/// Focused text input field inside [`InstallerStep::Oobe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OobeField {
    #[default]
    Username,
    Hostname,
}

/// Supported setup timezone presets.
const TIMEZONES: [(&str, &str); 3] = [
    ("Asia/Seoul (KST)", "Asia/Seoul (KST +09:00)"),
    ("UTC", "UTC (+00:00)"),
    ("America/Los_Angeles (PST)", "America/Los_Angeles (PST -08:00)"),
];

/// Bottom translucent status strip height in pixels.
const STATUS_BAR_H: u32 = 34;

/// Maximum visible disk rows at once in the DiskSelect card.
const MAX_VISIBLE_DISKS: usize = 4;

/// Interactive control identifier shared between layout, rendering, and mouse hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    StatusLangToggle,
    StatusShutdown,
    // Language step
    LangKorean,
    LangEnglish,
    TimezoneRow(usize),
    LangNext,
    // Welcome step
    WelcomeInstallNow,
    WelcomeTryLive,
    WelcomeBack,
    WelcomeShutdown,
    // License step
    LicenseScrollUp,
    LicenseScrollDown,
    LicenseCheckbox,
    LicenseBack,
    LicenseNext,
    // DiskSelect step
    DiskRow(usize),
    DiskBack,
    DiskTryLive,
    DiskInstall,
    // OOBE step
    OobeUsernameInput,
    OobeImeToggle,
    OobeHostnameInput,
    OobeThemeSwatch(usize),
    OobeAutoUpdateCheckbox,
    OobeFinish,
    // Complete step
    CompleteRestart,
    CompleteTryLive,
    CompleteShutdown,
    // Error step
    ErrorRetry,
    ErrorTryLive,
    ErrorReboot,
}

// ============================================================================
// AeroInstaller Main Struct
// ============================================================================

/// Stateful Windows Vista/7 Aero Glass OS Setup Wizard controller & renderer.
pub struct AeroInstaller {
    dwm: AeroDwm,
    screen_w: u32,
    screen_h: u32,
    step: InstallerStep,
    config: InstallConfig,
    firmware: BootFirmware,
    disks: Vec<StorageDeviceInfo>,
    selected_disk: Option<usize>,
    disk_scroll: usize,
    license_accepted: bool,
    license_scroll: usize,
    splash_start_ms: Option<u64>,
    splash_ticks: u32,
    splash_percent: u8,
    anim_tick: u32,
    install_progress: InstallProgress,
    install_report: Option<InstallReport>,
    oobe_focus: OobeField,
    ime: HangulIme,
    timezone_idx: usize,
    cursor_x: i32,
    cursor_y: i32,
    mouse_left_down: bool,
    pressed_control: Option<ControlId>,
}

impl AeroInstaller {
    /// Creates a new [`AeroInstaller`] sized to `(width, height)` for the detected firmware and disks.
    pub fn new(
        width: u32,
        height: u32,
        firmware: BootFirmware,
        disks: Vec<StorageDeviceInfo>,
    ) -> Self {
        let config = InstallConfig::default();
        let selected_disk = find_first_installable_disk(&disks);
        let dwm = AeroDwm::new(width, height, 0, config.theme);

        Self {
            dwm,
            screen_w: width,
            screen_h: height,
            step: InstallerStep::Splash,
            config,
            firmware,
            disks,
            selected_disk,
            disk_scroll: 0,
            license_accepted: false,
            license_scroll: 0,
            splash_start_ms: None,
            splash_ticks: 0,
            splash_percent: 8,
            anim_tick: 0,
            install_progress: InstallProgress::new(
                0,
                InstallStage::Partitioning,
                "설치를 시작하는 중...",
                "Starting installation...",
            ),
            install_report: None,
            oobe_focus: OobeField::Username,
            ime: HangulIme::with_mode(ImeMode::Hangul),
            timezone_idx: 0,
            cursor_x: (width / 2) as i32,
            cursor_y: (height / 2) as i32,
            mouse_left_down: false,
            pressed_control: None,
        }
    }

    /// Builder helper setting the initial UI language.
    pub fn with_language(mut self, lang: Language) -> Self {
        self.set_language(lang);
        self
    }

    /// Builder helper setting the initial wizard step (e.g., skipping Splash in tests).
    pub fn with_initial_step(mut self, step: InstallerStep) -> Self {
        self.step = step;
        self
    }

    /// Replaces the detected storage device list and refreshes the default disk selection.
    pub fn set_disks(&mut self, disks: Vec<StorageDeviceInfo>) {
        self.disks = disks;
        self.disk_scroll = 0;
        self.selected_disk = find_first_installable_disk(&self.disks);
    }

    /// Updates framebuffer resolution and re-renders the cached Aurora wallpaper.
    pub fn resize(&mut self, width: u32, height: u32) {
        if self.screen_w != width || self.screen_h != height {
            self.screen_w = width;
            self.screen_h = height;
            self.dwm.resize(width, height);
            self.cursor_x = self.cursor_x.clamp(0, (width as i32 - 1).max(0));
            self.cursor_y = self.cursor_y.clamp(0, (height as i32 - 1).max(0));
        }
    }

    /// Returns the active [`InstallerStep`].
    #[inline]
    pub fn step(&self) -> &InstallerStep {
        &self.step
    }

    /// Directly transitions to `step`.
    pub fn set_step(&mut self, step: InstallerStep) {
        self.pressed_control = None;
        self.step = step;
    }

    /// Returns the current [`InstallConfig`].
    #[inline]
    pub fn config(&self) -> &InstallConfig {
        &self.config
    }

    /// Mutably accesses the current [`InstallConfig`].
    #[inline]
    pub fn config_mut(&mut self) -> &mut InstallConfig {
        &mut self.config
    }

    /// Active UI language (`Korean` or `English`).
    #[inline]
    pub const fn language(&self) -> Language {
        self.config.language
    }

    /// Switches UI language live (also aligns IME default mode for convenience).
    pub fn set_language(&mut self, lang: Language) {
        self.config.language = lang;
        let desired_ime = match lang {
            Language::Korean => ImeMode::Hangul,
            Language::English => ImeMode::English,
        };
        if let Some(ch) = self.ime.set_mode(desired_ime) {
            if self.oobe_focus == OobeField::Username {
                push_limited(&mut self.config.username, ch, 32);
            }
        }
    }

    /// Returns the active Aero Glass theme color.
    #[inline]
    pub const fn theme(&self) -> AeroThemeColor {
        self.config.theme
    }

    /// Switches the Aero Glass theme color and immediately updates the cached Aurora wallpaper!
    pub fn set_theme(&mut self, theme: AeroThemeColor) {
        self.config.theme = theme;
        self.dwm.set_theme(theme);
    }

    /// Returns the active boot firmware badge (`UEFI` or `Legacy BIOS`).
    #[inline]
    pub const fn firmware(&self) -> BootFirmware {
        self.firmware
    }

    /// Returns the detected storage device slice.
    #[inline]
    pub fn disks(&self) -> &[StorageDeviceInfo] {
        &self.disks
    }

    /// Returns the currently selected disk index into [`Self::disks`], if any.
    #[inline]
    pub const fn selected_disk(&self) -> Option<usize> {
        self.selected_disk
    }

    /// Returns the active [`HangulIme`] state.
    #[inline]
    pub const fn ime(&self) -> &HangulIme {
        &self.ime
    }

    /// Returns the active [`OobeField`] focus in the OOBE screen.
    #[inline]
    pub const fn oobe_focus(&self) -> OobeField {
        self.oobe_focus
    }

    /// Returns the latest installation progress snapshot.
    #[inline]
    pub const fn install_progress(&self) -> &InstallProgress {
        &self.install_progress
    }

    /// Returns the verified [`InstallReport`] after installation completes.
    #[inline]
    pub const fn install_report(&self) -> Option<&InstallReport> {
        self.install_report.as_ref()
    }

    /// Updates live disk installation progress (called by kernel callback during `install_to_disk`).
    pub fn update_install_progress(&mut self, progress: InstallProgress) {
        self.install_progress = progress;
        self.anim_tick = self.anim_tick.wrapping_add(2);
    }

    /// Notifies the wizard that background/foreground disk installation has finished.
    pub fn on_install_finished(&mut self, result: Result<InstallReport, String>) {
        self.pressed_control = None;
        match result {
            Ok(report) => {
                self.install_report = Some(report);
                self.install_progress = InstallProgress::new(
                    100,
                    InstallStage::Completed,
                    "설치 및 검증이 완료되었습니다!",
                    "Installation and verification complete!",
                );
                self.oobe_focus = OobeField::Username;
                self.step = InstallerStep::Oobe;
            }
            Err(err_msg) => {
                self.step = InstallerStep::Error(err_msg);
            }
        }
    }

    // ========================================================================
    // Input Event Handling (Mouse Hover/Click + Full Keyboard + Korean IME)
    // ========================================================================

    /// Processes a single [`InputEvent`] and returns any resulting [`InstallerAction`].
    pub fn handle_input(&mut self, event: InputEvent) -> InstallerAction {
        match event {
            InputEvent::Tick { uptime_ms } => {
                self.anim_tick = self.anim_tick.wrapping_add(1);
                if matches!(self.step, InstallerStep::Splash) {
                    self.splash_ticks = self.splash_ticks.saturating_add(1);
                    let start = *self.splash_start_ms.get_or_insert(uptime_ms);
                    let elapsed = uptime_ms.saturating_sub(start);
                    let pct_time = ((elapsed.min(1500) * 100) / 1500) as u8;
                    let pct_ticks = ((self.splash_ticks.min(45) * 100) / 45) as u8;
                    self.splash_percent = pct_time.max(pct_ticks).max(8).min(100);
                    if self.splash_percent >= 100 {
                        self.step = InstallerStep::Language;
                    }
                }
                InstallerAction::None
            }
            InputEvent::MouseMove {
                x,
                y,
                dx,
                dy,
                absolute,
            } => {
                let max_x = (self.screen_w as i32 - 1).max(0);
                let max_y = (self.screen_h as i32 - 1).max(0);
                if absolute || (dx == 0 && dy == 0) {
                    self.cursor_x = x.clamp(0, max_x);
                    self.cursor_y = y.clamp(0, max_y);
                } else {
                    self.cursor_x = self.cursor_x.saturating_add(dx).clamp(0, max_x);
                    self.cursor_y = self.cursor_y.saturating_add(dy).clamp(0, max_y);
                }
                InstallerAction::None
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let max_x = (self.screen_w as i32 - 1).max(0);
                let max_y = (self.screen_h as i32 - 1).max(0);
                self.cursor_x = x.clamp(0, max_x);
                self.cursor_y = y.clamp(0, max_y);

                let prev_left = self.mouse_left_down;
                self.mouse_left_down = buttons.left;

                if buttons.left && !prev_left {
                    // Left mouse button pressed.
                    if matches!(self.step, InstallerStep::Splash) {
                        self.step = InstallerStep::Language;
                        return InstallerAction::None;
                    }
                    self.pressed_control = self.hit_test_control(self.cursor_x, self.cursor_y);
                    return InstallerAction::None;
                }

                if !buttons.left && prev_left {
                    // Left mouse button released.
                    let pressed = self.pressed_control.take();
                    let hovered = self.hit_test_control(self.cursor_x, self.cursor_y);
                    if let Some(ctrl) = pressed {
                        if Some(ctrl) == hovered {
                            return self.activate_control(ctrl);
                        }
                    }
                }
                InstallerAction::None
            }
            InputEvent::MouseScroll { delta_y, .. } => {
                match self.step {
                    InstallerStep::License => {
                        if delta_y < 0 {
                            self.license_scroll = self.license_scroll.saturating_add(1).min(12);
                        } else if delta_y > 0 {
                            self.license_scroll = self.license_scroll.saturating_sub(1);
                        }
                    }
                    InstallerStep::DiskSelect => {
                        let max_scroll = self.disks.len().saturating_sub(MAX_VISIBLE_DISKS);
                        if delta_y < 0 {
                            self.disk_scroll = self.disk_scroll.saturating_add(1).min(max_scroll);
                        } else if delta_y > 0 {
                            self.disk_scroll = self.disk_scroll.saturating_sub(1);
                        }
                    }
                    _ => {}
                }
                InstallerAction::None
            }
            InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            } => self.handle_key_down(code, ch, modifiers),
            InputEvent::KeyUp { .. } => InstallerAction::None,
        }
    }

    fn handle_key_down(
        &mut self,
        code: KeyCode,
        ch: Option<char>,
        modifiers: astralis_abi::Modifiers,
    ) -> InstallerAction {
        match self.step.clone() {
            InstallerStep::Splash => {
                if matches!(code, KeyCode::Enter | KeyCode::Space | KeyCode::Escape) {
                    self.step = InstallerStep::Language;
                }
                InstallerAction::None
            }
            InstallerStep::Language => {
                match code {
                    KeyCode::ArrowLeft => self.set_language(Language::Korean),
                    KeyCode::ArrowRight => self.set_language(Language::English),
                    KeyCode::Tab => self.set_language(self.config.language.toggle()),
                    KeyCode::ArrowUp => {
                        if self.timezone_idx > 0 {
                            self.select_timezone(self.timezone_idx - 1);
                        }
                    }
                    KeyCode::ArrowDown => {
                        if self.timezone_idx + 1 < TIMEZONES.len() {
                            self.select_timezone(self.timezone_idx + 1);
                        }
                    }
                    KeyCode::Enter | KeyCode::Space => {
                        self.step = InstallerStep::Welcome;
                    }
                    _ => {}
                }
                InstallerAction::None
            }
            InstallerStep::Welcome => match code {
                KeyCode::Enter => {
                    self.step = InstallerStep::License;
                    InstallerAction::None
                }
                KeyCode::Space => InstallerAction::EnterLiveDesktop,
                KeyCode::Escape => {
                    self.step = InstallerStep::Language;
                    InstallerAction::None
                }
                KeyCode::HangulToggle => {
                    self.set_language(self.config.language.toggle());
                    InstallerAction::None
                }
                _ => InstallerAction::None,
            },
            InstallerStep::License => {
                match code {
                    KeyCode::Space => {
                        self.license_accepted = !self.license_accepted;
                    }
                    KeyCode::ArrowDown | KeyCode::PageDown => {
                        self.license_scroll = self.license_scroll.saturating_add(1).min(12);
                    }
                    KeyCode::ArrowUp | KeyCode::PageUp => {
                        self.license_scroll = self.license_scroll.saturating_sub(1);
                    }
                    KeyCode::Enter => {
                        if self.license_accepted {
                            self.step = InstallerStep::DiskSelect;
                        }
                    }
                    KeyCode::Escape => {
                        self.step = InstallerStep::Welcome;
                    }
                    _ => {}
                }
                InstallerAction::None
            }
            InstallerStep::DiskSelect => match code {
                KeyCode::ArrowUp => {
                    self.step_disk_selection(-1);
                    InstallerAction::None
                }
                KeyCode::ArrowDown => {
                    self.step_disk_selection(1);
                    InstallerAction::None
                }
                KeyCode::Enter => self.begin_install_selected(),
                KeyCode::Escape => {
                    self.step = InstallerStep::License;
                    InstallerAction::None
                }
                _ => InstallerAction::None,
            },
            InstallerStep::Installing => InstallerAction::None,
            InstallerStep::Oobe => self.handle_oobe_key(code, ch, modifiers),
            InstallerStep::Complete => match code {
                KeyCode::Enter => InstallerAction::Reboot,
                KeyCode::Escape => InstallerAction::EnterLiveDesktop,
                _ => InstallerAction::None,
            },
            InstallerStep::Error(_) => match code {
                KeyCode::Enter => {
                    self.step = InstallerStep::DiskSelect;
                    InstallerAction::None
                }
                KeyCode::Escape => InstallerAction::EnterLiveDesktop,
                _ => InstallerAction::None,
            },
        }
    }

    fn handle_oobe_key(
        &mut self,
        code: KeyCode,
        ch: Option<char>,
        modifiers: astralis_abi::Modifiers,
    ) -> InstallerAction {
        match code {
            KeyCode::Tab => {
                self.flush_ime_to_username();
                self.oobe_focus = match self.oobe_focus {
                    OobeField::Username => OobeField::Hostname,
                    OobeField::Hostname => OobeField::Username,
                };
                return InstallerAction::None;
            }
            KeyCode::Enter => {
                return self.finish_oobe();
            }
            KeyCode::ArrowLeft | KeyCode::ArrowRight if modifiers.alt => {
                let themes = AeroThemeColor::ALL;
                let cur = themes
                    .iter()
                    .position(|&t| t == self.config.theme)
                    .unwrap_or(0);
                let next = if code == KeyCode::ArrowRight {
                    (cur + 1) % themes.len()
                } else {
                    (cur + themes.len() - 1) % themes.len()
                };
                self.set_theme(themes[next]);
                return InstallerAction::None;
            }
            KeyCode::ArrowUp => {
                self.flush_ime_to_username();
                self.oobe_focus = OobeField::Username;
                return InstallerAction::None;
            }
            KeyCode::ArrowDown => {
                self.flush_ime_to_username();
                self.oobe_focus = OobeField::Hostname;
                return InstallerAction::None;
            }
            _ => {}
        }

        match self.oobe_focus {
            OobeField::Username => {
                let out = self.ime.process_key(code, ch, modifiers);
                for c in out.committed.chars() {
                    if c != '/' && c != '\\' && !c.is_control() {
                        push_limited(&mut self.config.username, c, 32);
                    }
                }
                if out.delete_backward {
                    self.config.username.pop();
                }
            }
            OobeField::Hostname => {
                if code == KeyCode::Backspace {
                    self.config.hostname.pop();
                } else if !modifiers.ctrl && !modifiers.alt && !modifiers.super_key {
                    if let Some(c) = ch {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                            push_limited(&mut self.config.hostname, c, 32);
                        }
                    }
                }
            }
        }
        InstallerAction::None
    }

    fn flush_ime_to_username(&mut self) {
        if let Some(ch) = self.ime.flush() {
            if ch != '/' && ch != '\\' && !ch.is_control() {
                push_limited(&mut self.config.username, ch, 32);
            }
        }
    }

    fn select_timezone(&mut self, idx: usize) {
        if let Some(&(canonical, _)) = TIMEZONES.get(idx) {
            self.timezone_idx = idx;
            self.config.timezone = String::from(canonical);
        }
    }

    fn step_disk_selection(&mut self, delta: i32) {
        let installable: Vec<usize> = self
            .disks
            .iter()
            .enumerate()
            .filter_map(|(i, d)| is_disk_installable(d).then_some(i))
            .collect();
        if installable.is_empty() {
            self.selected_disk = None;
            return;
        }
        let cur_pos = self
            .selected_disk
            .and_then(|sel| installable.iter().position(|&i| i == sel))
            .unwrap_or(0);
        let next_pos = if delta < 0 {
            cur_pos.saturating_sub(1)
        } else {
            (cur_pos + 1).min(installable.len() - 1)
        };
        let target = installable[next_pos];
        self.selected_disk = Some(target);
        if target < self.disk_scroll {
            self.disk_scroll = target;
        } else if target >= self.disk_scroll + MAX_VISIBLE_DISKS {
            self.disk_scroll = target + 1 - MAX_VISIBLE_DISKS;
        }
    }

    fn begin_install_selected(&mut self) -> InstallerAction {
        let Some(disk_idx) = self.selected_disk else {
            return InstallerAction::None;
        };
        if !self
            .disks
            .get(disk_idx)
            .map(is_disk_installable)
            .unwrap_or(false)
        {
            return InstallerAction::None;
        }
        self.step = InstallerStep::Installing;
        self.install_report = None;
        self.install_progress = InstallProgress::new(
            0,
            InstallStage::Partitioning,
            "디스크 설치를 준비하는 중...",
            "Preparing disk installation...",
        );
        InstallerAction::BeginDiskInstall {
            disk_index: disk_idx,
            config: self.config.clone(),
        }
    }

    fn finish_oobe(&mut self) -> InstallerAction {
        self.flush_ime_to_username();
        self.config.username = self.config.sanitized_username();
        self.config.hostname = self.config.sanitized_hostname();
        self.step = InstallerStep::Complete;
        InstallerAction::SaveOobeConfig(self.config.clone())
    }

    fn activate_control(&mut self, ctrl: ControlId) -> InstallerAction {
        match ctrl {
            ControlId::StatusLangToggle => {
                self.set_language(self.config.language.toggle());
                InstallerAction::None
            }
            ControlId::StatusShutdown | ControlId::WelcomeShutdown | ControlId::CompleteShutdown => {
                InstallerAction::Shutdown
            }
            ControlId::LangKorean => {
                self.set_language(Language::Korean);
                InstallerAction::None
            }
            ControlId::LangEnglish => {
                self.set_language(Language::English);
                InstallerAction::None
            }
            ControlId::TimezoneRow(idx) => {
                self.select_timezone(idx);
                InstallerAction::None
            }
            ControlId::LangNext => {
                self.step = InstallerStep::Welcome;
                InstallerAction::None
            }
            ControlId::WelcomeInstallNow => {
                self.step = InstallerStep::License;
                InstallerAction::None
            }
            ControlId::WelcomeTryLive
            | ControlId::DiskTryLive
            | ControlId::CompleteTryLive
            | ControlId::ErrorTryLive => InstallerAction::EnterLiveDesktop,
            ControlId::WelcomeBack => {
                self.step = InstallerStep::Language;
                InstallerAction::None
            }
            ControlId::LicenseScrollUp => {
                self.license_scroll = self.license_scroll.saturating_sub(2);
                InstallerAction::None
            }
            ControlId::LicenseScrollDown => {
                self.license_scroll = self.license_scroll.saturating_add(2).min(12);
                InstallerAction::None
            }
            ControlId::LicenseCheckbox => {
                self.license_accepted = !self.license_accepted;
                InstallerAction::None
            }
            ControlId::LicenseBack => {
                self.step = InstallerStep::Welcome;
                InstallerAction::None
            }
            ControlId::LicenseNext => {
                if self.license_accepted {
                    self.step = InstallerStep::DiskSelect;
                }
                InstallerAction::None
            }
            ControlId::DiskRow(idx) => {
                if self
                    .disks
                    .get(idx)
                    .map(is_disk_installable)
                    .unwrap_or(false)
                {
                    self.selected_disk = Some(idx);
                }
                InstallerAction::None
            }
            ControlId::DiskBack => {
                self.step = InstallerStep::License;
                InstallerAction::None
            }
            ControlId::DiskInstall => self.begin_install_selected(),
            ControlId::OobeUsernameInput => {
                self.oobe_focus = OobeField::Username;
                InstallerAction::None
            }
            ControlId::OobeImeToggle => {
                if let Some(ch) = self.ime.toggle_mode() {
                    if ch != '/' && ch != '\\' && !ch.is_control() {
                        push_limited(&mut self.config.username, ch, 32);
                    }
                }
                self.oobe_focus = OobeField::Username;
                InstallerAction::None
            }
            ControlId::OobeHostnameInput => {
                self.flush_ime_to_username();
                self.oobe_focus = OobeField::Hostname;
                InstallerAction::None
            }
            ControlId::OobeThemeSwatch(idx) => {
                if let Some(&theme) = AeroThemeColor::ALL.get(idx) {
                    self.set_theme(theme);
                }
                InstallerAction::None
            }
            ControlId::OobeAutoUpdateCheckbox => {
                self.config.auto_update = !self.config.auto_update;
                InstallerAction::None
            }
            ControlId::OobeFinish => self.finish_oobe(),
            ControlId::CompleteRestart | ControlId::ErrorReboot => InstallerAction::Reboot,
            ControlId::ErrorRetry => {
                self.step = InstallerStep::DiskSelect;
                InstallerAction::None
            }
        }
    }

    // ========================================================================
    // Unified Layout Geometry (Shared Between Rendering & Hit-Testing)
    // ========================================================================

    fn window_rect_for_step(&self) -> Rect {
        let usable_h = self.screen_h.saturating_sub(STATUS_BAR_H);
        let (pref_w, pref_h) = match self.step {
            InstallerStep::Splash => (480, 300),
            InstallerStep::Language => (640, 456),
            InstallerStep::Welcome => (620, 412),
            InstallerStep::License => (680, 480),
            InstallerStep::DiskSelect => (740, 512),
            InstallerStep::Installing => (680, 472),
            InstallerStep::Oobe => (700, 524),
            InstallerStep::Complete => (640, 430),
            InstallerStep::Error(_) => (600, 356),
        };
        let w = pref_w.min(self.screen_w.saturating_sub(24).max(320));
        let h = pref_h.min(usable_h.saturating_sub(24).max(260));
        let x = ((self.screen_w as i32) - (w as i32)) / 2;
        let y = ((usable_h as i32) - (h as i32)) / 2;
        Rect::new(x.max(0), y.max(0), w, h)
    }

    fn status_bar_controls(&self) -> (Rect, Rect, Rect) {
        let y = self.screen_h.saturating_sub(STATUS_BAR_H) as i32;
        let fw_rect = Rect::new(12, y + 6, 118, 22);
        let lang_rect = Rect::new(fw_rect.right() + 8, y + 6, 74, 22);
        let shut_rect = Rect::new((self.screen_w as i32) - 96, y + 6, 84, 22);
        (fw_rect, lang_rect, shut_rect)
    }

    fn controls_for_current_step(&self) -> Vec<(ControlId, Rect)> {
        let mut list = Vec::new();
        if !matches!(self.step, InstallerStep::Splash) {
            let (_, lang_rect, shut_rect) = self.status_bar_controls();
            list.push((ControlId::StatusLangToggle, lang_rect));
            if !matches!(self.step, InstallerStep::Installing) {
                list.push((ControlId::StatusShutdown, shut_rect));
            }
        }

        let win = self.window_rect_for_step();
        let client = window_client_rect(win, false);
        if client.is_empty() {
            return list;
        }

        match self.step {
            InstallerStep::Splash | InstallerStep::Installing => {}
            InstallerStep::Language => {
                let lay = LanguageLayout::compute(client);
                list.push((ControlId::LangKorean, lay.btn_ko));
                list.push((ControlId::LangEnglish, lay.btn_en));
                for (i, r) in lay.tz_rows.iter().enumerate() {
                    list.push((ControlId::TimezoneRow(i), *r));
                }
                list.push((ControlId::LangNext, lay.btn_next));
            }
            InstallerStep::Welcome => {
                let lay = WelcomeLayout::compute(client);
                list.push((ControlId::WelcomeInstallNow, lay.btn_install));
                list.push((ControlId::WelcomeTryLive, lay.btn_live));
                list.push((ControlId::WelcomeBack, lay.btn_back));
                list.push((ControlId::WelcomeShutdown, lay.btn_shutdown));
            }
            InstallerStep::License => {
                let lay = LicenseLayout::compute(client);
                list.push((ControlId::LicenseScrollUp, lay.btn_scroll_up));
                list.push((ControlId::LicenseScrollDown, lay.btn_scroll_down));
                list.push((ControlId::LicenseCheckbox, lay.checkbox));
                list.push((ControlId::LicenseBack, lay.btn_back));
                list.push((ControlId::LicenseNext, lay.btn_next));
            }
            InstallerStep::DiskSelect => {
                let lay = DiskLayout::compute(client, self.disks.len(), self.disk_scroll);
                for (disk_idx, r) in lay.rows {
                    list.push((ControlId::DiskRow(disk_idx), r));
                }
                list.push((ControlId::DiskBack, lay.btn_back));
                if !self.has_installable_disk() {
                    list.push((ControlId::DiskTryLive, lay.btn_try_live));
                }
                list.push((ControlId::DiskInstall, lay.btn_install));
            }
            InstallerStep::Oobe => {
                let lay = OobeLayout::compute(client);
                list.push((ControlId::OobeUsernameInput, lay.input_user));
                list.push((ControlId::OobeImeToggle, lay.btn_ime));
                list.push((ControlId::OobeHostnameInput, lay.input_host));
                for (i, r) in lay.swatches.iter().enumerate() {
                    list.push((ControlId::OobeThemeSwatch(i), *r));
                }
                list.push((ControlId::OobeAutoUpdateCheckbox, lay.chk_update));
                list.push((ControlId::OobeFinish, lay.btn_finish));
            }
            InstallerStep::Complete => {
                let lay = CompleteLayout::compute(client);
                list.push((ControlId::CompleteRestart, lay.btn_restart));
                list.push((ControlId::CompleteTryLive, lay.btn_live));
                list.push((ControlId::CompleteShutdown, lay.btn_shutdown));
            }
            InstallerStep::Error(_) => {
                let lay = ErrorLayout::compute(client);
                list.push((ControlId::ErrorRetry, lay.btn_retry));
                list.push((ControlId::ErrorTryLive, lay.btn_live));
                list.push((ControlId::ErrorReboot, lay.btn_reboot));
            }
        }
        list
    }

    fn hit_test_control(&self, x: i32, y: i32) -> Option<ControlId> {
        for (id, rect) in self.controls_for_current_step() {
            if rect.contains(x, y) {
                return Some(id);
            }
        }
        None
    }

    fn is_hovered(&self, ctrl: ControlId, rect: Rect) -> bool {
        let _ = ctrl;
        rect.contains(self.cursor_x, self.cursor_y)
    }

    fn is_pressed(&self, ctrl: ControlId, rect: Rect) -> bool {
        self.mouse_left_down && self.pressed_control == Some(ctrl) && rect.contains(self.cursor_x, self.cursor_y)
    }

    fn has_installable_disk(&self) -> bool {
        self.disks.iter().any(is_disk_installable)
    }

    // ========================================================================
    // Full-Frame Aero Setup Rendering
    // ========================================================================

    /// Renders the complete Windows Vista/7 Aero Setup Wizard frame into a tight `width * height`
    /// ARGB framebuffer (`0xAARRGGBB`).
    pub fn render(
        &mut self,
        fb: &mut [u32],
        width: u32,
        height: u32,
        font: &FontRenderer<'_>,
    ) {
        if width == 0 || height == 0 || fb.len() < (width as usize).saturating_mul(height as usize)
        {
            return;
        }
        self.resize(width, height);
        let mut canvas = Canvas::from_tight(fb, width, height);
        self.render_to_canvas(&mut canvas, font);
    }

    /// Renders the complete Windows Vista/7 Aero Setup Wizard frame onto an existing [`Canvas`].
    pub fn render_to_canvas(&mut self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let w = canvas.width();
        let h = canvas.height();
        if w == 0 || h == 0 {
            return;
        }
        self.resize(w, h);

        // 1. Blit cached procedural Astralis Aurora wallpaper backdrop.
        let bounds = canvas.bounds();
        self.dwm.blit_wallpaper(canvas, bounds);

        // 2. Render active setup wizard step.
        match self.step.clone() {
            InstallerStep::Splash => self.render_splash(canvas, font),
            InstallerStep::Language => self.render_language(canvas, font),
            InstallerStep::Welcome => self.render_welcome(canvas, font),
            InstallerStep::License => self.render_license(canvas, font),
            InstallerStep::DiskSelect => self.render_disk_select(canvas, font),
            InstallerStep::Installing => self.render_installing(canvas, font),
            InstallerStep::Oobe => self.render_oobe(canvas, font),
            InstallerStep::Complete => self.render_complete(canvas, font),
            InstallerStep::Error(msg) => self.render_error(canvas, font, &msg),
        }

        // 3. Bottom translucent Aero status strip (firmware badge + live KR/EN toggle + power).
        if !matches!(self.step, InstallerStep::Splash) {
            self.render_status_bar(canvas, font);
        }

        // 4. Crisp Windows Vista/7 Aero pointer cursor on top.
        draw_aero_cursor(canvas, self.cursor_x, self.cursor_y);
    }

    fn render_status_bar(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let palette = AeroPalette::from_theme(self.config.theme);
        let bar_rect = Rect::new(
            0,
            self.screen_h.saturating_sub(STATUS_BAR_H) as i32,
            self.screen_w,
            STATUS_BAR_H,
        );
        let opts = AeroGlassOptions {
            theme: self.config.theme,
            blur_radius: 5,
            opacity: 190,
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
        draw_aero_glass_panel_ex(canvas, bar_rect, opts);
        canvas.fill_rect_alpha(Rect::new(0, bar_rect.y, self.screen_w, 1), 0x80FF_FFFF);

        let (fw_rect, lang_rect, shut_rect) = self.status_bar_controls();

        // Firmware badge (`UEFI` or `Legacy BIOS`)
        let (fw_text, fw_bg) = match self.firmware {
            BootFirmware::Uefi => ("UEFI 64-bit", 0xFF1F_74BC),
            BootFirmware::LegacyBios => ("Legacy BIOS", 0xFF9C_6420),
        };
        draw_aero_badge(canvas, fw_rect, fw_text, fw_bg, 0xFFFF_FFFF, font);

        // Live KR/EN switch badge
        let lang_hovered = self.is_hovered(ControlId::StatusLangToggle, lang_rect);
        let lang_label = match self.config.language {
            Language::Korean => "한국어",
            Language::English => "English",
        };
        let lang_bg = if lang_hovered {
            0xFF2E_8CE0
        } else {
            0xFF2A_4D74
        };
        draw_aero_badge(canvas, lang_rect, lang_label, lang_bg, 0xFFFF_FFFF, font);

        // Centered subtle branding text
        let brand = "Astralis OS 1.0 Aero Setup";
        let (bw, bh) = font.measure_str(12, brand);
        let bx = (self.screen_w as i32 - bw as i32) / 2;
        let by = bar_rect.y + ((STATUS_BAR_H as i32 - bh as i32) / 2);
        if bx > lang_rect.right() + 12 && bx + (bw as i32) < shut_rect.x - 12 {
            canvas.draw_text(font, 12, bx, by, brand, 0xD8E8_F4FF);
        }

        // Subtle Shut Down button on right (disabled/hidden during active disk write!)
        if !matches!(self.step, InstallerStep::Installing) {
            let shut_hov = self.is_hovered(ControlId::StatusShutdown, shut_rect);
            let shut_bg = if shut_hov { 0xFFD0_3B32 } else { 0xFF84_2B2B };
            let shut_lbl = match self.config.language {
                Language::Korean => "종료",
                Language::English => "Shut Down",
            };
            draw_aero_badge(canvas, shut_rect, shut_lbl, shut_bg, 0xFFFF_FFFF, font);
        }
    }

    fn draw_step_breadcrumb(&self, canvas: &mut Canvas<'_>, client: Rect, active_idx: usize, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let labels: [&str; 5] = match lang {
            Language::Korean => ["1. 언어", "2. 라이선스", "3. 디스크", "4. 설치", "5. 초기 설정"],
            Language::English => ["1. Language", "2. License", "3. Disk", "4. Install", "5. Setup"],
        };
        let bar = Rect::new(client.x + 14, client.y + 8, client.w.saturating_sub(28), 26);
        canvas.fill_rounded_gradient_v(bar, 4, 0xFFEA_F2FA, 0xFFDC_E8F5);
        canvas.stroke_rounded_rect(bar, 4, 0xFFB8_CCE0);

        let seg_w = (bar.w / 5).max(1);
        for (i, label) in labels.iter().enumerate() {
            let sx = bar.x + (i as i32) * (seg_w as i32);
            let seg = Rect::new(sx + 2, bar.y + 2, seg_w.saturating_sub(4), bar.h.saturating_sub(4));
            let text_col = if i == active_idx {
                canvas.fill_rounded_gradient_v(seg, 3, 0xFF42_9AE6, 0xFF1C_6CB8);
                canvas.stroke_rounded_rect(seg, 3, 0xFF15_5696);
                0xFFFF_FFFF
            } else if i < active_idx {
                canvas.fill_rounded_rect(seg, 3, 0x5028_B464);
                0xFF12_5C34
            } else {
                0xFF60_7286
            };
            let (tw, th) = font.measure_str(12, label);
            let tx = seg.x + ((seg.w as i32 - tw as i32) / 2);
            let ty = seg.y + ((seg.h as i32 - th as i32) / 2);
            canvas.draw_text_clipped(font, 12, seg.inset(2, 0), tx, ty, label, text_col);
        }
    }

    // ------------------------------------------------------------------------
    // Step 0: Splash Screen
    // ------------------------------------------------------------------------

    fn render_splash(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let panel = self.window_rect_for_step();
        let palette = AeroPalette::from_theme(self.config.theme);

        draw_aero_glass_panel(
            canvas,
            panel,
            10,
            self.config.theme,
            self.dwm.blur_radius,
            175,
        );

        let cx = panel.x + (panel.w as i32) / 2;
        let orb_cy = panel.y + 84;

        // Animated breathing outer halo around Astralis Orb
        let pulse = ((self.anim_tick / 2) % 24) as i32;
        let pulse_r = 44 + (if pulse < 12 { pulse } else { 24 - pulse }) / 2;
        canvas.draw_circle_aa(cx, orb_cy, pulse_r as u32, with_alpha(palette.accent_light, 0x30));
        draw_aero_start_orb(canvas, cx, orb_cy, 36, true, true, self.config.theme);

        // Glowing title "Astralis OS 1.0"
        let title = "Astralis OS 1.0";
        let (tw, th) = font.measure_str(22, title);
        canvas.draw_text_glow(
            font,
            22,
            cx - (tw as i32) / 2,
            orb_cy + 48,
            title,
            0xFF0A_1A2E,
            0xF0FF_FFFF,
        );

        // Tagline
        let tagline = tr(lang, TextKey::OsTagline);
        let (sw, _) = font.measure_str(14, tagline);
        canvas.draw_text_clipped(
            font,
            14,
            panel.inset(16, 8),
            cx - (sw as i32) / 2,
            orb_cy + 54 + th as i32,
            tagline,
            0xF4F4_FAFF,
        );

        // Animated glowing emerald Aero progress bar
        let bar_w = panel.w.saturating_sub(96).max(160);
        let bar_rect = Rect::new(cx - (bar_w as i32) / 2, panel.bottom() - 78, bar_w, 20);
        draw_aero_progress_bar(canvas, bar_rect, self.splash_percent, self.anim_tick);

        // Status subtitle + hint
        let status = match lang {
            Language::Korean => "설치 프로그램을 시작하는 중...",
            Language::English => "Starting Astralis OS Setup...",
        };
        let (lw, _) = font.measure_str(12, status);
        canvas.draw_text(
            font,
            12,
            cx - (lw as i32) / 2,
            bar_rect.bottom() + 12,
            status,
            0xE8EC_F6FF,
        );

        // Top-right firmware badge on splash
        let fw_text = self.firmware.as_str();
        let fw_badge = Rect::new((self.screen_w as i32) - 118, 14, 104, 22);
        draw_aero_badge(canvas, fw_badge, fw_text, 0xCC1E_4878, 0xFFFF_FFFF, font);
    }

    // ------------------------------------------------------------------------
    // Step 1: Language & Timezone
    // ------------------------------------------------------------------------

    fn render_language(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerTitle),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        self.draw_step_breadcrumb(canvas, client, 0, font);
        let lay = LanguageLayout::compute(client);

        // Header with mini Astralis orb
        draw_aero_start_orb(canvas, client.x + 34, lay.header_y + 18, 16, false, false, self.config.theme);
        canvas.draw_text_clipped(
            font,
            16,
            Rect::new(client.x + 58, lay.header_y, client.w.saturating_sub(72), 24),
            client.x + 58,
            lay.header_y + 2,
            tr(lang, TextKey::InstallerStepLanguage),
            0xFF0E_3A6A,
        );
        canvas.draw_text_clipped(
            font,
            12,
            Rect::new(client.x + 58, lay.header_y + 22, client.w.saturating_sub(72), 20),
            client.x + 58,
            lay.header_y + 24,
            tr(lang, TextKey::InstallerSelectLangPrompt),
            0xFF4C_5E72,
        );

        // Language selection card
        let lang_card_title = match lang {
            Language::Korean => "표시 언어 (Display Language)",
            Language::English => "Display Language (표시 언어)",
        };
        let _ = draw_aero_panel_card(canvas, lay.lang_card, Some(lang_card_title), font);

        draw_aero_button(
            canvas,
            lay.btn_ko,
            "한국어 (Korean)",
            lang == Language::Korean,
            self.is_hovered(ControlId::LangKorean, lay.btn_ko),
            self.is_pressed(ControlId::LangKorean, lay.btn_ko),
            false,
            font,
        );
        draw_aero_button(
            canvas,
            lay.btn_en,
            "English (US)",
            lang == Language::English,
            self.is_hovered(ControlId::LangEnglish, lay.btn_en),
            self.is_pressed(ControlId::LangEnglish, lay.btn_en),
            false,
            font,
        );

        // Timezone selection card
        let tz_title = match lang {
            Language::Korean => "표준 시간대 (Time Zone)",
            Language::English => "Time Zone",
        };
        let _ = draw_aero_panel_card(canvas, lay.tz_card, Some(tz_title), font);

        for (i, &(_canon, display)) in TIMEZONES.iter().enumerate() {
            let row = lay.tz_rows[i];
            let sub = if i == self.timezone_idx {
                Some(match lang {
                    Language::Korean => "선택됨",
                    Language::English => "Selected",
                })
            } else {
                None
            };
            draw_aero_list_row(
                canvas,
                row,
                display,
                sub,
                i == self.timezone_idx,
                self.is_hovered(ControlId::TimezoneRow(i), row),
                font,
            );
        }

        // Keyboard layout note
        canvas.draw_text_clipped(
            font,
            12,
            Rect::new(client.x + 18, lay.kb_y, client.w.saturating_sub(36), 18),
            client.x + 18,
            lay.kb_y,
            tr(lang, TextKey::InstallerKeyboardLayout),
            0xFF52_6478,
        );

        // Footer separator & Next button
        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        let next_label = match lang {
            Language::Korean => "다음 (Next) >",
            Language::English => "Next >",
        };
        draw_aero_button(
            canvas,
            lay.btn_next,
            next_label,
            true,
            self.is_hovered(ControlId::LangNext, lay.btn_next),
            self.is_pressed(ControlId::LangNext, lay.btn_next),
            false,
            font,
        );
    }

    // ------------------------------------------------------------------------
    // Step 2: Welcome ("지금 설치 / Install Now" Hero Window)
    // ------------------------------------------------------------------------

    fn render_welcome(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerTitle),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        let lay = WelcomeLayout::compute(client);
        let palette = AeroPalette::from_theme(self.config.theme);

        // Hero Aero gradient banner inside the window
        canvas.fill_rounded_gradient_v(
            lay.hero_banner,
            6,
            lighten(palette.accent, 195),
            0xFFE6_F1FA,
        );
        canvas.stroke_rounded_rect(lay.hero_banner, 6, 0xFFB8_D0E6);

        let cx = lay.hero_banner.x + (lay.hero_banner.w as i32) / 2;
        let orb_y = lay.hero_banner.y + 44;
        draw_aero_start_orb(canvas, cx, orb_y, 28, true, false, self.config.theme);

        let heading = "Astralis OS 1.0";
        let (hw, _) = font.measure_str(20, heading);
        canvas.draw_text_glow(
            font,
            20,
            cx - (hw as i32) / 2,
            orb_y + 34,
            heading,
            0xFF0A_223E,
            0xE0FF_FFFF,
        );

        let sub = tr(lang, TextKey::OsTagline);
        let (sw, _) = font.measure_str(13, sub);
        canvas.draw_text_clipped(
            font,
            13,
            lay.hero_banner.inset(12, 4),
            cx - (sw as i32) / 2,
            orb_y + 62,
            sub,
            0xFF32_4A66,
        );

        // Feature pills row
        let pills = [
            ("UEFI + BIOS Dual Boot", 0xFF1F_6FB0),
            ("AstralisFS WAL", 0xFF1A_8268),
            ("A/B Auto-Update", 0xFF3E_62A8),
        ];
        let pill_w = 152u32;
        let gap = 10i32;
        let total_w = (pill_w as i32) * 3 + gap * 2;
        let start_x = cx - total_w / 2;
        let pill_y = lay.hero_banner.bottom() - 30;
        for (i, (label, bg)) in pills.iter().enumerate() {
            let r = Rect::new(start_x + (i as i32) * (pill_w as i32 + gap), pill_y, pill_w, 22);
            draw_aero_badge(canvas, r, label, *bg, 0xFFFF_FFFF, font);
        }

        // Large glossy primary "지금 설치 (Install Now)" button
        let install_lbl = match lang {
            Language::Korean => "지금 설치 (Install Now)",
            Language::English => "Install Now",
        };
        draw_aero_button(
            canvas,
            lay.btn_install,
            install_lbl,
            true,
            self.is_hovered(ControlId::WelcomeInstallNow, lay.btn_install),
            self.is_pressed(ControlId::WelcomeInstallNow, lay.btn_install),
            false,
            font,
        );

        // Secondary "라이브 데스크톱 체험 (Try Live Desktop)" button
        let live_lbl = match lang {
            Language::Korean => "라이브 데스크톱 체험 (Try Live Desktop)",
            Language::English => "Try Live Desktop",
        };
        draw_aero_button(
            canvas,
            lay.btn_live,
            live_lbl,
            false,
            self.is_hovered(ControlId::WelcomeTryLive, lay.btn_live),
            self.is_pressed(ControlId::WelcomeTryLive, lay.btn_live),
            false,
            font,
        );

        // Bottom footer inside hero window: Back + Firmware badge + Shut Down
        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        let back_lbl = match lang {
            Language::Korean => "< 이전",
            Language::English => "< Back",
        };
        draw_aero_button(
            canvas,
            lay.btn_back,
            back_lbl,
            false,
            self.is_hovered(ControlId::WelcomeBack, lay.btn_back),
            self.is_pressed(ControlId::WelcomeBack, lay.btn_back),
            false,
            font,
        );

        let fw_lbl = format!("Boot: {}", self.firmware.as_str());
        let fw_pill = Rect::new(lay.btn_back.right() + 12, lay.btn_back.y + 3, 148, 22);
        let fw_col = match self.firmware {
            BootFirmware::Uefi => 0xFF1F_74BC,
            BootFirmware::LegacyBios => 0xFF9C_6420,
        };
        draw_aero_badge(canvas, fw_pill, &fw_lbl, fw_col, 0xFFFF_FFFF, font);

        draw_aero_button(
            canvas,
            lay.btn_shutdown,
            tr(lang, TextKey::PowerShutDown),
            false,
            self.is_hovered(ControlId::WelcomeShutdown, lay.btn_shutdown),
            self.is_pressed(ControlId::WelcomeShutdown, lay.btn_shutdown),
            false,
            font,
        );
    }

    // ------------------------------------------------------------------------
    // Step 3: Software License Agreement
    // ------------------------------------------------------------------------

    fn render_license(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerStepLicense),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        self.draw_step_breadcrumb(canvas, client, 1, font);
        let lay = LicenseLayout::compute(client);

        let card_title = match lang {
            Language::Korean => "Astralis OS 1.0 사용권 계약 및 주요 특징",
            Language::English => "Astralis OS 1.0 License Terms & Key Features",
        };
        let inner = draw_aero_panel_card(canvas, lay.card, Some(card_title), font);

        // Recessed white scrollable document box inside card
        let text_area = Rect::new(
            inner.x,
            inner.y,
            inner.w.saturating_sub(26),
            inner.h,
        );
        canvas.fill_rounded_rect(text_area, 3, 0xFFFF_FFFF);
        canvas.stroke_rounded_rect(text_area, 3, 0xFFC0_CCD8);

        let doc_lines = build_license_lines(lang, tr(lang, TextKey::InstallerLicenseBody));
        let wrapped = wrap_paragraph_lines(&doc_lines, font, 13, text_area.w.saturating_sub(16));

        let line_h = 19i32;
        let max_lines = ((text_area.h.saturating_sub(12)) as i32 / line_h).max(1) as usize;
        let max_scroll = wrapped.len().saturating_sub(max_lines);
        let scroll = self.license_scroll.min(max_scroll);

        let clip = text_area.inset(8, 6);
        for (i, line) in wrapped.iter().skip(scroll).take(max_lines).enumerate() {
            let y = clip.y + (i as i32) * line_h;
            let color = if line.starts_with('[') || line.starts_with("Astralis OS 1.0") {
                0xFF0E_4A8A
            } else {
                0xFF1D_2938
            };
            canvas.draw_text_clipped(font, 13, clip, clip.x, y, line, color);
        }

        // Scroll up/down mini Aero buttons on right edge
        draw_aero_button(
            canvas,
            lay.btn_scroll_up,
            "^",
            false,
            self.is_hovered(ControlId::LicenseScrollUp, lay.btn_scroll_up),
            self.is_pressed(ControlId::LicenseScrollUp, lay.btn_scroll_up),
            scroll == 0,
            font,
        );
        draw_aero_button(
            canvas,
            lay.btn_scroll_down,
            "v",
            false,
            self.is_hovered(ControlId::LicenseScrollDown, lay.btn_scroll_down),
            self.is_pressed(ControlId::LicenseScrollDown, lay.btn_scroll_down),
            scroll >= max_scroll,
            font,
        );

        // Agree checkbox
        draw_aero_checkbox(
            canvas,
            lay.checkbox,
            tr(lang, TextKey::InstallerAcceptLicense),
            self.license_accepted,
            self.is_hovered(ControlId::LicenseCheckbox, lay.checkbox),
            font,
        );

        // Footer buttons
        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        let back_lbl = match lang {
            Language::Korean => "< 이전",
            Language::English => "< Back",
        };
        let next_lbl = match lang {
            Language::Korean => "다음 >",
            Language::English => "Next >",
        };
        draw_aero_button(
            canvas,
            lay.btn_back,
            back_lbl,
            false,
            self.is_hovered(ControlId::LicenseBack, lay.btn_back),
            self.is_pressed(ControlId::LicenseBack, lay.btn_back),
            false,
            font,
        );
        draw_aero_button(
            canvas,
            lay.btn_next,
            next_lbl,
            true,
            self.is_hovered(ControlId::LicenseNext, lay.btn_next),
            self.is_pressed(ControlId::LicenseNext, lay.btn_next),
            !self.license_accepted,
            font,
        );
    }

    // ------------------------------------------------------------------------
    // Step 4: Disk Selection & Dual-Boot Partition Preview
    // ------------------------------------------------------------------------

    fn render_disk_select(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerStepDisk),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        self.draw_step_breadcrumb(canvas, client, 2, font);
        let lay = DiskLayout::compute(client, self.disks.len(), self.disk_scroll);

        // Top warning banner
        canvas.fill_rounded_gradient_v(lay.warn_strip, 4, 0xFFFF_F9E8, 0xFFFF_F0CC);
        canvas.stroke_rounded_rect(lay.warn_strip, 4, 0xFFE2_BE66);
        canvas.draw_text_clipped(
            font,
            12,
            lay.warn_strip.inset(10, 4),
            lay.warn_strip.x + 10,
            lay.warn_strip.y + 7,
            tr(lang, TextKey::InstallerDiskWarning),
            0xFF6B_4A08,
        );

        let card_title = match lang {
            Language::Korean => "감지된 스토리지 장치 (설치 대상 디스크를 선택하세요)",
            Language::English => "Detected Storage Drives (Select target installation disk)",
        };
        let _ = draw_aero_panel_card(canvas, lay.card, Some(card_title), font);

        if self.disks.is_empty() || !self.has_installable_disk() {
            // No installable disk warning box
            let empty_box = Rect::new(lay.card.x + 18, lay.card.y + 46, lay.card.w.saturating_sub(36), 110);
            canvas.fill_rounded_gradient_v(empty_box, 5, 0xFFFF_F0F0, 0xFFFF_E0E0);
            canvas.stroke_rounded_rect(empty_box, 5, 0xFFD9_7A7A);
            canvas.draw_text_clipped(
                font,
                14,
                empty_box.inset(14, 10),
                empty_box.x + 14,
                empty_box.y + 18,
                tr(lang, TextKey::InstallerNoDiskFound),
                0xFF96_1C1C,
            );
            let hint = match lang {
                Language::Korean => {
                    "QEMU/VMware에서 쓰기 가능한 SATA/NVMe/IDE 디스크를 연결하거나 라이브 데스크톱을 체험하세요."
                }
                Language::English => {
                    "Attach a writable SATA/NVMe/IDE disk in QEMU/VMware, or try Live Desktop."
                }
            };
            let wrapped = wrap_paragraph_lines(&[hint], font, 12, empty_box.w.saturating_sub(28));
            for (i, line) in wrapped.iter().take(3).enumerate() {
                canvas.draw_text_clipped(
                    font,
                    12,
                    empty_box.inset(14, 10),
                    empty_box.x + 14,
                    empty_box.y + 46 + (i as i32) * 18,
                    line,
                    0xFF62_2A2A,
                );
            }
        }

        // Render visible disk rows (even if optical-only, show them dimmed so user sees what was detected)
        for (disk_idx, row_rect) in &lay.rows {
            if let Some(dev) = self.disks.get(*disk_idx) {
                let installable = is_disk_installable(dev);
                let selected = self.selected_disk == Some(*disk_idx);
                let hovered = installable && self.is_hovered(ControlId::DiskRow(*disk_idx), *row_rect);

                // Row background using Aero list row highlight
                draw_aero_list_row(canvas, *row_rect, "", None, selected, hovered, font);
                if !selected && !hovered {
                    canvas.stroke_rounded_rect(*row_rect, 3, 0xFFD4_DEE8);
                }

                // 1. Procedural SSD/HDD/Optical icon on left
                draw_drive_icon(
                    canvas,
                    Rect::new(row_rect.x + 8, row_rect.y + 8, 30, 30),
                    dev.bus,
                    dev.is_ssd,
                );

                // 2. Bus type pill badge (`SATA3`, `NVMe`, `IDE`, `CD-ROM`, ...)
                let (bus_lbl, bus_bg) = bus_badge_style(dev);
                let badge_rect = Rect::new(row_rect.x + 44, row_rect.y + 12, 58, 22);
                draw_aero_badge(canvas, badge_rect, bus_lbl, bus_bg, 0xFFFF_FFFF, font);

                // 3. Drive name + model
                let model = if dev.model.is_empty() {
                    dev.bus.as_str()
                } else {
                    dev.model.as_str()
                };
                let title_str = format!("{}  —  {}", dev.name, model);
                let media_kind = if matches!(dev.bus, StorageBus::Satapi | StorageBus::Atapi) {
                    match lang {
                        Language::Korean => "광학 드라이브 (설치 불가)",
                        Language::English => "Optical Drive (Read-only)",
                    }
                } else if dev.read_only {
                    match lang {
                        Language::Korean => "읽기 전용 (설치 불가)",
                        Language::English => "Read-only",
                    }
                } else if dev.is_ssd {
                    "SSD"
                } else {
                    "HDD"
                };

                let cap_str = format_capacity(dev.capacity_bytes());
                let right_str = format!("{cap_str}  [{media_kind}]");
                let (rw, _) = font.measure_str(12, &right_str);

                let text_x = badge_rect.right() + 10;
                let right_x = (row_rect.right() - 10 - rw as i32).max(text_x + 80);
                let title_col = if installable {
                    if selected { 0xFF0A_2442 } else { 0xFF14_1E2C }
                } else {
                    0xFF7A_8694
                };

                canvas.draw_text_clipped(
                    font,
                    14,
                    Rect::from_ltrb(text_x, row_rect.y + 4, right_x - 8, row_rect.bottom() - 4),
                    text_x,
                    row_rect.y + 14,
                    &title_str,
                    title_col,
                );
                canvas.draw_text_clipped(
                    font,
                    12,
                    Rect::from_ltrb(right_x, row_rect.y + 4, row_rect.right() - 6, row_rect.bottom() - 4),
                    right_x,
                    row_rect.y + 15,
                    &right_str,
                    if installable { 0xFF3E_5268 } else { 0xFF8C_96A2 },
                );
            }
        }

        // Visual GPT Dual-Boot partition layout bar at bottom of card
        let bar = lay.part_preview;
        canvas.draw_text(
            font,
            12,
            bar.x,
            bar.y - 16,
            match lang {
                Language::Korean => "생성될 듀얼 부트 GPT 파티션 레이아웃:",
                Language::English => "Planned Dual-Boot GPT Partition Layout:",
            },
            0xFF36_4A62,
        );
        let w_bios = (bar.w * 14 / 100).max(76);
        let w_esp = (bar.w * 24 / 100).max(112);
        let w_root = bar.w.saturating_sub(w_bios + w_esp + 4);
        let r_bios = Rect::new(bar.x, bar.y, w_bios, bar.h);
        let r_esp = Rect::new(r_bios.right() + 2, bar.y, w_esp, bar.h);
        let r_root = Rect::new(r_esp.right() + 2, bar.y, w_root, bar.h);

        draw_aero_badge(canvas, r_bios, "BIOS Boot", 0xFF7B_5E3B, 0xFFFF_FFFF, font);
        draw_aero_badge(canvas, r_esp, "EFI ESP (FAT32)", 0xFF1F_74BC, 0xFFFF_FFFF, font);
        draw_aero_badge(canvas, r_root, "AstralisFS Root (/)", 0xFF1B_8A5A, 0xFFFF_FFFF, font);

        // Footer buttons
        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        let back_lbl = match lang {
            Language::Korean => "< 이전",
            Language::English => "< Back",
        };
        draw_aero_button(
            canvas,
            lay.btn_back,
            back_lbl,
            false,
            self.is_hovered(ControlId::DiskBack, lay.btn_back),
            self.is_pressed(ControlId::DiskBack, lay.btn_back),
            false,
            font,
        );

        if !self.has_installable_disk() {
            draw_aero_button(
                canvas,
                lay.btn_try_live,
                tr(lang, TextKey::BtnTryLive),
                false,
                self.is_hovered(ControlId::DiskTryLive, lay.btn_try_live),
                self.is_pressed(ControlId::DiskTryLive, lay.btn_try_live),
                false,
                font,
            );
        }

        let install_lbl = match lang {
            Language::Korean => "포맷 및 설치 (Format & Install)",
            Language::English => "Format & Install",
        };
        let can_install = self
            .selected_disk
            .and_then(|idx| self.disks.get(idx))
            .map(is_disk_installable)
            .unwrap_or(false);
        draw_aero_button(
            canvas,
            lay.btn_install,
            install_lbl,
            true,
            self.is_hovered(ControlId::DiskInstall, lay.btn_install),
            self.is_pressed(ControlId::DiskInstall, lay.btn_install),
            !can_install,
            font,
        );
    }

    // ------------------------------------------------------------------------
    // Step 5: Installing (6-Step Animated Windows 7 Setup Checklist)
    // ------------------------------------------------------------------------

    fn render_installing(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerStepProgress),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        self.draw_step_breadcrumb(canvas, client, 3, font);

        let sub = match lang {
            Language::Korean => {
                "Astralis OS 1.0을 디스크에 설치하는 중입니다. 설치가 끝날 때까지 전원을 끄지 마세요."
            }
            Language::English => {
                "Installing Astralis OS 1.0 to your disk. Please do not turn off your computer."
            }
        };
        canvas.draw_text_clipped(
            font,
            13,
            Rect::new(client.x + 18, client.y + 44, client.w.saturating_sub(36), 22),
            client.x + 18,
            client.y + 46,
            sub,
            0xFF36_4A62,
        );

        let card_rect = Rect::new(
            client.x + 16,
            client.y + 74,
            client.w.saturating_sub(32),
            client.h.saturating_sub(162),
        );
        let card_title = match lang {
            Language::Korean => "설치 진행 단계",
            Language::English => "Installation Progress",
        };
        let inner = draw_aero_panel_card(canvas, card_rect, Some(card_title), font);

        let active_idx = self.install_progress.stage.step_index();
        let row_h = ((inner.h / 6).clamp(26, 38)) as i32;

        for (i, &stage) in InstallStage::ALL_STEPS.iter().enumerate() {
            let ry = inner.y + (i as i32) * row_h;
            let row = Rect::new(inner.x, ry, inner.w, (row_h - 3).max(20) as u32);
            let done = i < active_idx;
            let active = i == active_idx;

            if active {
                canvas.fill_rounded_gradient_v(row, 4, 0xFFE8_F5FF, 0xFFD2_EBFC);
                canvas.stroke_rounded_rect(row, 4, 0xFF7A_B8E6);
            }

            let icon_cx = row.x + 16;
            let icon_cy = row.y + (row.h as i32) / 2;
            if done {
                // Crisp emerald checkmark circle
                canvas.draw_circle_aa(icon_cx, icon_cy, 9, 0xFF1F_A850);
                canvas.stroke_circle_aa(icon_cx, icon_cy, 9, 0xFF14_7838);
                canvas.draw_line(icon_cx - 4, icon_cy, icon_cx - 1, icon_cy + 3, 0xFFFF_FFFF);
                canvas.draw_line(icon_cx - 1, icon_cy + 3, icon_cx + 4, icon_cy - 3, 0xFFFF_FFFF);
            } else if active {
                // Animated spinning cyan/emerald ring
                canvas.stroke_circle_aa(icon_cx, icon_cy, 9, 0xFF9E_C8E8);
                let phase = (self.anim_tick / 2) % 8;
                let offsets: [(i32, i32); 8] = [
                    (0, -7),
                    (5, -5),
                    (7, 0),
                    (5, 5),
                    (0, 7),
                    (-5, 5),
                    (-7, 0),
                    (-5, -5),
                ];
                let (dx, dy) = offsets[phase as usize];
                canvas.draw_circle_aa(icon_cx + dx, icon_cy + dy, 3, 0xFF1A_82D8);
                let (dx2, dy2) = offsets[((phase + 7) % 8) as usize];
                canvas.draw_circle_aa(icon_cx + dx2, icon_cy + dy2, 2, 0xAA48_B8F8);
            } else {
                // Subtle pending bullet
                canvas.stroke_circle_aa(icon_cx, icon_cy, 7, 0xFFA4_B2C2);
            }

            let label = stage.title(lang);
            let col = if done {
                0xFF17_5C34
            } else if active {
                0xFF0A_2A4E
            } else {
                0xFF6B_7B8E
            };
            let (_, th) = font.measure_str(14, label);
            let ty = row.y + ((row.h as i32 - th as i32) / 2);
            canvas.draw_text_clipped(
                font,
                14,
                Rect::from_ltrb(row.x + 34, row.y, row.right() - 78, row.bottom()),
                row.x + 34,
                ty,
                label,
                col,
            );

            let badge_txt = if done {
                match lang {
                    Language::Korean => "완료",
                    Language::English => "Done",
                }
            } else if active {
                match lang {
                    Language::Korean => "진행 중...",
                    Language::English => "Active...",
                }
            } else {
                ""
            };
            if !badge_txt.is_empty() {
                let (bw, _) = font.measure_str(12, badge_txt);
                canvas.draw_text(
                    font,
                    12,
                    row.right() - (bw as i32) - 10,
                    ty + 1,
                    badge_txt,
                    if done { 0xFF1B_8A46 } else { 0xFF18_68B8 },
                );
            }
        }

        // Bottom live detail line + animated emerald Aero progress bar
        let detail_y = client.bottom() - 68;
        let pct_str = format!("{}%", self.install_progress.percent);
        let (pw, _) = font.measure_str(14, &pct_str);
        canvas.draw_text_clipped(
            font,
            13,
            Rect::new(client.x + 18, detail_y, client.w.saturating_sub(pw + 46), 20),
            client.x + 18,
            detail_y,
            self.install_progress.detail(lang),
            0xFF20_344A,
        );
        canvas.draw_text(
            font,
            14,
            client.right() - (pw as i32) - 18,
            detail_y,
            &pct_str,
            0xFF0E_5A2E,
        );

        let bar_rect = Rect::new(
            client.x + 16,
            client.bottom() - 40,
            client.w.saturating_sub(32),
            22,
        );
        draw_aero_progress_bar(canvas, bar_rect, self.install_progress.percent, self.anim_tick);
    }

    // ------------------------------------------------------------------------
    // Step 6: OOBE (Username + HangulIme, Hostname, 6 Live Aero Theme Swatches, Auto-Update)
    // ------------------------------------------------------------------------

    fn render_oobe(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerStepOobe),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        self.draw_step_breadcrumb(canvas, client, 4, font);
        let lay = OobeLayout::compute(client);
        let caret_visible = ((self.anim_tick / 15) % 2) == 0;

        // 1. Account & Computer Name card
        let acct_title = match lang {
            Language::Korean => "사용자 계정 및 컴퓨터 이름",
            Language::English => "User Account & Computer Name",
        };
        let _ = draw_aero_panel_card(canvas, lay.account_card, Some(acct_title), font);

        canvas.draw_text(
            font,
            13,
            lay.input_user.x,
            lay.input_user.y - 19,
            tr(lang, TextKey::InstallerUsernameLabel),
            0xFF24_364C,
        );
        let user_focused = self.oobe_focus == OobeField::Username;
        draw_aero_text_input(
            canvas,
            lay.input_user,
            &self.config.username,
            if user_focused {
                self.ime.composing_char()
            } else {
                None
            },
            "user",
            user_focused,
            caret_visible,
            font,
        );

        // Clickable Korean/English IME mode pill beside username box
        let (ime_lbl, ime_bg) = match self.ime.mode() {
            ImeMode::Hangul => ("한글", 0xFF1F_74BC),
            ImeMode::English => ("EN", 0xFF52_6880),
        };
        let ime_bg_eff = if self.is_hovered(ControlId::OobeImeToggle, lay.btn_ime) {
            lighten(ime_bg, 26)
        } else {
            ime_bg
        };
        draw_aero_badge(canvas, lay.btn_ime, ime_lbl, ime_bg_eff, 0xFFFF_FFFF, font);

        canvas.draw_text(
            font,
            13,
            lay.input_host.x,
            lay.input_host.y - 19,
            tr(lang, TextKey::InstallerHostnameLabel),
            0xFF24_364C,
        );
        let host_focused = self.oobe_focus == OobeField::Hostname;
        draw_aero_text_input(
            canvas,
            lay.input_host,
            &self.config.hostname,
            None,
            "ASTRALIS-PC",
            host_focused,
            caret_visible,
            font,
        );

        // 2. 6 Live-Previewing Aero Glass Theme Color Swatches Card
        let _ = draw_aero_panel_card(
            canvas,
            lay.theme_card,
            Some(tr(lang, TextKey::InstallerThemeLabel)),
            font,
        );

        for (i, &theme) in AeroThemeColor::ALL.iter().enumerate() {
            let sw = lay.swatches[i];
            let selected = self.config.theme == theme;
            let hovered = self.is_hovered(ControlId::OobeThemeSwatch(i), sw);

            if selected || hovered {
                let aura = if selected { 0x9028_A8FF } else { 0x5450_B8FF };
                canvas.fill_rounded_rect(sw.outset(3, 3), 8, aura);
            }

            let tile_h = sw.h.saturating_sub(20).max(24);
            let tile = Rect::new(sw.x, sw.y, sw.w, tile_h);
            let solid = 0xFF00_0000 | (theme.accent_rgb() & 0x00FF_FFFF);
            let top_col = lighten(solid, 78);
            let bot_col = darken(solid, 28);
            let split = (tile.h * 46 / 100).max(1);
            canvas.fill_rounded_gradient_v_corners(
                Rect::new(tile.x, tile.y, tile.w, split),
                5,
                5,
                0,
                0,
                top_col,
                solid,
            );
            canvas.fill_rounded_gradient_v_corners(
                Rect::new(tile.x, tile.y + split as i32, tile.w, tile.h - split),
                0,
                0,
                5,
                5,
                darken(solid, 10),
                bot_col,
            );
            // Glossy glass sheen diagonal stripe
            canvas.fill_rect_alpha(Rect::new(tile.x + 2, tile.y + 2, tile.w.saturating_sub(4), 3), 0x80FF_FFFF);
            canvas.stroke_rounded_rect(tile.inset(1, 1), 4, 0xB8FF_FFFF);
            canvas.stroke_rounded_rect(
                tile,
                5,
                if selected { 0xFF0E_4E94 } else { 0xFF5A_6C80 },
            );

            // Checkmark indicator inside selected swatch
            if selected {
                let cx = tile.x + (tile.w as i32) / 2;
                let cy = tile.y + (tile.h as i32) / 2;
                canvas.draw_circle_aa(cx, cy, 9, 0xC8FF_FFFF);
                canvas.draw_line(cx - 4, cy, cx - 1, cy + 3, 0xFF0C_3E78);
                canvas.draw_line(cx - 1, cy + 3, cx + 4, cy - 3, 0xFF0C_3E78);
            }

            // Theme label beneath swatch
            let name = theme.name(lang);
            let (nw, _) = font.measure_str(12, name);
            let nx = sw.x + ((sw.w as i32 - nw as i32) / 2);
            canvas.draw_text_clipped(
                font,
                12,
                Rect::new(sw.x - 4, tile.bottom() + 2, sw.w + 8, 18),
                nx,
                tile.bottom() + 4,
                name,
                if selected { 0xFF0E_4684 } else { 0xFF3E_5064 },
            );
        }

        // 3. Auto-Update Checkbox
        let auto_lbl = match lang {
            Language::Korean => "A/B 슬롯 자동 업데이트 활성화 (권장)",
            Language::English => "Enable automatic A/B slot updates (recommended)",
        };
        draw_aero_checkbox(
            canvas,
            lay.chk_update,
            auto_lbl,
            self.config.auto_update,
            self.is_hovered(ControlId::OobeAutoUpdateCheckbox, lay.chk_update),
            font,
        );

        // 4. Footer Finish button
        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        let finish_lbl = match lang {
            Language::Korean => "설정 완료 (Finish Setup)",
            Language::English => "Finish Setup",
        };
        draw_aero_button(
            canvas,
            lay.btn_finish,
            finish_lbl,
            true,
            self.is_hovered(ControlId::OobeFinish, lay.btn_finish),
            self.is_pressed(ControlId::OobeFinish, lay.btn_finish),
            false,
            font,
        );
    }

    // ------------------------------------------------------------------------
    // Step 7: Installation Complete Celebration Card
    // ------------------------------------------------------------------------

    fn render_complete(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let client = draw_aero_window(
            canvas,
            tr(lang, TextKey::InstallerStepComplete),
            win,
            true,
            false,
            CaptionButton::None,
            self.config.theme,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        let lay = CompleteLayout::compute(client);
        let cx = client.x + (client.w as i32) / 2;

        // Celebration emerald glass emblem
        let emblem_y = client.y + 46;
        canvas.draw_circle_aa(cx, emblem_y, 32, 0x3820_C864);
        canvas.draw_circle_aa(cx, emblem_y, 26, 0xFF1D_A854);
        canvas.draw_circle_aa(cx, emblem_y - 8, 17, 0x54FF_FFFF);
        canvas.stroke_circle_aa(cx, emblem_y, 26, 0xFF0E_6832);
        // Thick crisp white checkmark
        canvas.draw_line(cx - 10, emblem_y + 1, cx - 2, emblem_y + 9, 0xFFFF_FFFF);
        canvas.draw_line(cx - 10, emblem_y + 2, cx - 2, emblem_y + 10, 0xFFFF_FFFF);
        canvas.draw_line(cx - 2, emblem_y + 9, cx + 11, emblem_y - 7, 0xFFFF_FFFF);
        canvas.draw_line(cx - 2, emblem_y + 10, cx + 11, emblem_y - 6, 0xFFFF_FFFF);

        let headline = match lang {
            Language::Korean => "Astralis OS 설치가 완료되었습니다!",
            Language::English => "Astralis OS installation is complete!",
        };
        let (hw, _) = font.measure_str(18, headline);
        canvas.draw_text_glow(
            font,
            18,
            cx - (hw as i32) / 2,
            emblem_y + 36,
            headline,
            0xFF0A_3A22,
            0xD0FF_FFFF,
        );

        let sub = tr(lang, TextKey::InstallerCompleteSubtitle);
        let (sw, _) = font.measure_str(13, sub);
        canvas.draw_text_clipped(
            font,
            13,
            client.inset(16, 4),
            cx - (sw as i32) / 2,
            emblem_y + 64,
            sub,
            0xFF34_4A60,
        );

        // Installation summary card
        let sum_title = match lang {
            Language::Korean => "설치 요약 및 안내",
            Language::English => "Installation Summary",
        };
        let inner = draw_aero_panel_card(canvas, lay.summary_card, Some(sum_title), font);

        let user_line = format!(
            "{}: {}@{}   |   {}: {}",
            tr(lang, TextKey::InstallerUsernameLabel),
            self.config.sanitized_username(),
            self.config.sanitized_hostname(),
            tr(lang, TextKey::InstallerThemeLabel),
            self.config.theme.name(lang),
        );
        canvas.draw_text_clipped(font, 12, inner, inner.x, inner.y, &user_line, 0xFF1C_2E42);

        if let Some(ref rep) = self.install_report {
            let disk_line = match lang {
                Language::Korean => format!(
                    "듀얼 부트 검증 완료: GPT + FAT32 ESP ({}) + AstralisFS ({})",
                    format_capacity(rep.esp_sectors * 512),
                    format_capacity(rep.root_sectors * 512),
                ),
                Language::English => format!(
                    "Dual-Boot Verified: GPT + FAT32 ESP ({}) + AstralisFS ({})",
                    format_capacity(rep.esp_sectors * 512),
                    format_capacity(rep.root_sectors * 512),
                ),
            };
            canvas.draw_text_clipped(
                font,
                12,
                inner,
                inner.x,
                inner.y + 20,
                &disk_line,
                0xFF16_6438,
            );
        }

        let eject_hint = match lang {
            Language::Korean => {
                "참고: 가상 머신 또는 PC에서 설치 ISO를 분리한 뒤 재부팅하면 설치된 디스크로 즉시 부팅됩니다."
            }
            Language::English => {
                "Note: Eject the installation ISO if needed, then restart to boot directly from disk."
            }
        };
        let wrapped_hint = wrap_paragraph_lines(&[eject_hint], font, 12, inner.w);
        let hint_y0 = if self.install_report.is_some() {
            inner.y + 42
        } else {
            inner.y + 24
        };
        for (i, line) in wrapped_hint.iter().take(2).enumerate() {
            canvas.draw_text_clipped(
                font,
                12,
                inner,
                inner.x,
                hint_y0 + (i as i32) * 18,
                line,
                0xFF52_6478,
            );
        }

        // Primary Restart Now + Continue Live + Shut Down buttons
        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        draw_aero_button(
            canvas,
            lay.btn_shutdown,
            tr(lang, TextKey::PowerShutDown),
            false,
            self.is_hovered(ControlId::CompleteShutdown, lay.btn_shutdown),
            self.is_pressed(ControlId::CompleteShutdown, lay.btn_shutdown),
            false,
            font,
        );

        let live_lbl = match lang {
            Language::Korean => "라이브로 계속 탐색",
            Language::English => "Continue in Live Mode",
        };
        draw_aero_button(
            canvas,
            lay.btn_live,
            live_lbl,
            false,
            self.is_hovered(ControlId::CompleteTryLive, lay.btn_live),
            self.is_pressed(ControlId::CompleteTryLive, lay.btn_live),
            false,
            font,
        );

        let restart_lbl = match lang {
            Language::Korean => "지금 다시 시작 (Restart Now)",
            Language::English => "Restart Now",
        };
        draw_aero_button(
            canvas,
            lay.btn_restart,
            restart_lbl,
            true,
            self.is_hovered(ControlId::CompleteRestart, lay.btn_restart),
            self.is_pressed(ControlId::CompleteRestart, lay.btn_restart),
            false,
            font,
        );
    }

    // ------------------------------------------------------------------------
    // Step 8: Installation Error Recovery Screen
    // ------------------------------------------------------------------------

    fn render_error(&self, canvas: &mut Canvas<'_>, font: &FontRenderer<'_>, msg: &str) {
        let lang = self.config.language;
        let win = self.window_rect_for_step();
        let title = match lang {
            Language::Korean => "Astralis OS 설치 오류",
            Language::English => "Astralis OS Installation Error",
        };
        let client = draw_aero_window(
            canvas,
            title,
            win,
            true,
            false,
            CaptionButton::None,
            AeroThemeColor::Ruby,
            self.dwm.blur_radius,
            self.dwm.glass_opacity,
            font,
        );
        if client.is_empty() {
            return;
        }

        let lay = ErrorLayout::compute(client);
        let card = Rect::new(
            client.x + 16,
            client.y + 16,
            client.w.saturating_sub(32),
            client.h.saturating_sub(82),
        );
        let inner = draw_aero_panel_card(canvas, card, Some(tr(lang, TextKey::StatusError)), font);

        // Ruby error emblem
        let icx = inner.x + 22;
        let icy = inner.y + 26;
        canvas.draw_circle_aa(icx, icy, 16, 0xFFD4_3232);
        canvas.stroke_circle_aa(icx, icy, 16, 0xFF8C_1616);
        canvas.draw_line(icx - 6, icy - 6, icx + 6, icy + 6, 0xFFFF_FFFF);
        canvas.draw_line(icx + 6, icy - 6, icx - 6, icy + 6, 0xFFFF_FFFF);

        let wrapped = wrap_paragraph_lines(&[msg], font, 13, inner.w.saturating_sub(56));
        for (i, line) in wrapped.iter().take(6).enumerate() {
            canvas.draw_text_clipped(
                font,
                13,
                Rect::from_ltrb(inner.x + 50, inner.y + 6, inner.right(), inner.bottom()),
                inner.x + 50,
                inner.y + 10 + (i as i32) * 20,
                line,
                0xFF6B_1818,
            );
        }

        draw_aero_separator(canvas, client.x + 14, lay.footer_y - 10, client.w.saturating_sub(28), false);
        draw_aero_button(
            canvas,
            lay.btn_reboot,
            tr(lang, TextKey::PowerRestart),
            false,
            self.is_hovered(ControlId::ErrorReboot, lay.btn_reboot),
            self.is_pressed(ControlId::ErrorReboot, lay.btn_reboot),
            false,
            font,
        );
        draw_aero_button(
            canvas,
            lay.btn_live,
            tr(lang, TextKey::BtnTryLive),
            false,
            self.is_hovered(ControlId::ErrorTryLive, lay.btn_live),
            self.is_pressed(ControlId::ErrorTryLive, lay.btn_live),
            false,
            font,
        );
        let retry_lbl = match lang {
            Language::Korean => "다시 시도",
            Language::English => "Try Again",
        };
        draw_aero_button(
            canvas,
            lay.btn_retry,
            retry_lbl,
            true,
            self.is_hovered(ControlId::ErrorRetry, lay.btn_retry),
            self.is_pressed(ControlId::ErrorRetry, lay.btn_retry),
            false,
            font,
        );
    }
}

// ============================================================================
// Step Layout Structs (Single Source of Truth for Drawing & Hit-Testing)
// ============================================================================

struct LanguageLayout {
    header_y: i32,
    lang_card: Rect,
    btn_ko: Rect,
    btn_en: Rect,
    tz_card: Rect,
    tz_rows: [Rect; 3],
    kb_y: i32,
    footer_y: i32,
    btn_next: Rect,
}

impl LanguageLayout {
    fn compute(client: Rect) -> Self {
        let header_y = client.y + 42;
        let card_x = client.x + 16;
        let card_w = client.w.saturating_sub(32);

        let lang_card = Rect::new(card_x, header_y + 46, card_w, 86);
        let half_w = (lang_card.w.saturating_sub(36)) / 2;
        let btn_ko = Rect::new(lang_card.x + 12, lang_card.y + 40, half_w, 34);
        let btn_en = Rect::new(btn_ko.right() + 12, lang_card.y + 40, half_w, 34);

        let tz_card = Rect::new(card_x, lang_card.bottom() + 12, card_w, 138);
        let row_w = tz_card.w.saturating_sub(24);
        let tz_rows = [
            Rect::new(tz_card.x + 12, tz_card.y + 38, row_w, 28),
            Rect::new(tz_card.x + 12, tz_card.y + 70, row_w, 28),
            Rect::new(tz_card.x + 12, tz_card.y + 102, row_w, 28),
        ];

        let kb_y = tz_card.bottom() + 10;
        let footer_y = client.bottom() - 42;
        let btn_next = Rect::new(client.right() - 156, footer_y, 140, 30);

        Self {
            header_y,
            lang_card,
            btn_ko,
            btn_en,
            tz_card,
            tz_rows,
            kb_y,
            footer_y,
            btn_next,
        }
    }
}

struct WelcomeLayout {
    hero_banner: Rect,
    btn_install: Rect,
    btn_live: Rect,
    footer_y: i32,
    btn_back: Rect,
    btn_shutdown: Rect,
}

impl WelcomeLayout {
    fn compute(client: Rect) -> Self {
        let hero_banner = Rect::new(client.x + 18, client.y + 14, client.w.saturating_sub(36), 178);
        let cx = client.x + (client.w as i32) / 2;
        let bw = 310u32.min(client.w.saturating_sub(48));
        let btn_install = Rect::new(cx - (bw as i32) / 2, hero_banner.bottom() + 20, bw, 44);
        let btn_live = Rect::new(cx - (bw as i32) / 2, btn_install.bottom() + 12, bw, 36);
        let footer_y = client.bottom() - 42;
        let btn_back = Rect::new(client.x + 16, footer_y, 96, 28);
        let btn_shutdown = Rect::new(client.right() - 126, footer_y, 110, 28);
        Self {
            hero_banner,
            btn_install,
            btn_live,
            footer_y,
            btn_back,
            btn_shutdown,
        }
    }
}

struct LicenseLayout {
    card: Rect,
    btn_scroll_up: Rect,
    btn_scroll_down: Rect,
    checkbox: Rect,
    footer_y: i32,
    btn_back: Rect,
    btn_next: Rect,
}

impl LicenseLayout {
    fn compute(client: Rect) -> Self {
        let card = Rect::new(
            client.x + 16,
            client.y + 44,
            client.w.saturating_sub(32),
            client.h.saturating_sub(142),
        );
        let scroll_x = card.right() - 34;
        let btn_scroll_up = Rect::new(scroll_x, card.y + 40, 22, 24);
        let btn_scroll_down = Rect::new(scroll_x, card.bottom() - 34, 22, 24);
        let checkbox = Rect::new(client.x + 20, card.bottom() + 14, client.w.saturating_sub(40), 24);
        let footer_y = client.bottom() - 42;
        let btn_back = Rect::new(client.x + 16, footer_y, 104, 30);
        let btn_next = Rect::new(client.right() - 136, footer_y, 120, 30);
        Self {
            card,
            btn_scroll_up,
            btn_scroll_down,
            checkbox,
            footer_y,
            btn_back,
            btn_next,
        }
    }
}

struct DiskLayout {
    warn_strip: Rect,
    card: Rect,
    rows: Vec<(usize, Rect)>,
    part_preview: Rect,
    footer_y: i32,
    btn_back: Rect,
    btn_try_live: Rect,
    btn_install: Rect,
}

impl DiskLayout {
    fn compute(client: Rect, disk_count: usize, scroll: usize) -> Self {
        let warn_strip = Rect::new(client.x + 16, client.y + 42, client.w.saturating_sub(32), 28);
        let card = Rect::new(
            client.x + 16,
            warn_strip.bottom() + 10,
            client.w.saturating_sub(32),
            client.h.saturating_sub(142),
        );

        let mut rows = Vec::new();
        let row_w = card.w.saturating_sub(28);
        let row_y0 = card.y + 40;
        let visible_end = (scroll + MAX_VISIBLE_DISKS).min(disk_count);
        for (slot, disk_idx) in (scroll..visible_end).enumerate() {
            let r = Rect::new(card.x + 14, row_y0 + (slot as i32) * 52, row_w, 46);
            if r.bottom() <= card.bottom() - 44 {
                rows.push((disk_idx, r));
            }
        }

        let part_preview = Rect::new(card.x + 14, card.bottom() - 32, row_w, 22);
        let footer_y = client.bottom() - 42;
        let btn_back = Rect::new(client.x + 16, footer_y, 100, 30);
        let btn_try_live = Rect::new(btn_back.right() + 10, footer_y, 178, 30);
        let btn_install = Rect::new(client.right() - 236, footer_y, 220, 30);

        Self {
            warn_strip,
            card,
            rows,
            part_preview,
            footer_y,
            btn_back,
            btn_try_live,
            btn_install,
        }
    }
}

struct OobeLayout {
    account_card: Rect,
    input_user: Rect,
    btn_ime: Rect,
    input_host: Rect,
    theme_card: Rect,
    swatches: [Rect; 6],
    chk_update: Rect,
    footer_y: i32,
    btn_finish: Rect,
}

impl OobeLayout {
    fn compute(client: Rect) -> Self {
        let x = client.x + 16;
        let w = client.w.saturating_sub(32);

        let account_card = Rect::new(x, client.y + 44, w, 152);
        let field_x = account_card.x + 16;
        let field_w = account_card.w.saturating_sub(32);
        let btn_ime_w = 54u32;
        let input_user = Rect::new(
            field_x,
            account_card.y + 62,
            field_w.saturating_sub(btn_ime_w + 8),
            28,
        );
        let btn_ime = Rect::new(input_user.right() + 8, input_user.y + 2, btn_ime_w, 24);
        let input_host = Rect::new(field_x, account_card.y + 116, field_w, 28);

        let theme_card = Rect::new(x, account_card.bottom() + 12, w, 134);
        let inner_w = theme_card.w.saturating_sub(28);
        let gap = 10u32;
        let sw_w = ((inner_w.saturating_sub(gap * 5)) / 6).max(40);
        let mut swatches = [Rect::EMPTY; 6];
        for (i, sw) in swatches.iter_mut().enumerate() {
            let sx = theme_card.x + 14 + (i as i32) * ((sw_w + gap) as i32);
            *sw = Rect::new(sx, theme_card.y + 44, sw_w, 76);
        }

        let chk_update = Rect::new(x + 4, theme_card.bottom() + 14, w, 24);
        let footer_y = client.bottom() - 42;
        let btn_finish = Rect::new(client.right() - 204, footer_y, 188, 30);

        Self {
            account_card,
            input_user,
            btn_ime,
            input_host,
            theme_card,
            swatches,
            chk_update,
            footer_y,
            btn_finish,
        }
    }
}

struct CompleteLayout {
    summary_card: Rect,
    footer_y: i32,
    btn_shutdown: Rect,
    btn_live: Rect,
    btn_restart: Rect,
}

impl CompleteLayout {
    fn compute(client: Rect) -> Self {
        let summary_card = Rect::new(
            client.x + 18,
            client.y + 144,
            client.w.saturating_sub(36),
            152,
        );
        let footer_y = client.bottom() - 44;
        let btn_shutdown = Rect::new(client.x + 16, footer_y, 108, 32);
        let btn_restart = Rect::new(client.right() - 216, footer_y, 200, 32);
        let btn_live = Rect::new(btn_restart.x - 172, footer_y, 162, 32);
        Self {
            summary_card,
            footer_y,
            btn_shutdown,
            btn_live,
            btn_restart,
        }
    }
}

struct ErrorLayout {
    footer_y: i32,
    btn_reboot: Rect,
    btn_live: Rect,
    btn_retry: Rect,
}

impl ErrorLayout {
    fn compute(client: Rect) -> Self {
        let footer_y = client.bottom() - 44;
        let btn_reboot = Rect::new(client.x + 16, footer_y, 110, 30);
        let btn_retry = Rect::new(client.right() - 134, footer_y, 118, 30);
        let btn_live = Rect::new(btn_retry.x - 178, footer_y, 168, 30);
        Self {
            footer_y,
            btn_reboot,
            btn_live,
            btn_retry,
        }
    }
}

// ============================================================================
// Pure-Integer UI Helpers (Icons, Formatting, Word-Wrap, Disk Filtering)
// ============================================================================

fn is_disk_installable(dev: &StorageDeviceInfo) -> bool {
    !dev.read_only
        && !matches!(dev.bus, StorageBus::Satapi | StorageBus::Atapi)
        && dev.total_sectors > 0
        && (dev.sector_size == 512 || dev.sector_size == 0)
}

fn find_first_installable_disk(disks: &[StorageDeviceInfo]) -> Option<usize> {
    disks.iter().position(is_disk_installable)
}

fn bus_badge_style(dev: &StorageDeviceInfo) -> (&'static str, u32) {
    match dev.bus {
        StorageBus::AhciSata => {
            if dev.link_speed.contains("3.0") || dev.link_speed.contains("II") {
                ("SATA2", 0xFF28_72A8)
            } else {
                ("SATA3", 0xFF1A_78C2)
            }
        }
        StorageBus::Nvme => ("NVMe", 0xFF0E_8A8A),
        StorageBus::IdeAta => ("IDE", 0xFF56_687C),
        StorageBus::VirtIo => ("VirtIO", 0xFF4C_5EA8),
        StorageBus::RamDisk => ("RAM", 0xFF74_4CA8),
        StorageBus::Satapi | StorageBus::Atapi => ("CD-ROM", 0xFF7C_8692),
        StorageBus::Unknown => ("DISK", 0xFF60_6E7E),
    }
}

/// Formats byte capacity in pure integer math (`GiB`, `MiB`, `KiB`).
pub fn format_capacity(bytes: u64) -> String {
    const KIB: u128 = 1024;
    const MIB: u128 = 1024 * 1024;
    const GIB: u128 = 1024 * 1024 * 1024;
    let b = bytes as u128;
    if b >= GIB {
        let tenths = (b * 10) / GIB;
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    } else if b >= MIB {
        format!("{} MiB", b / MIB)
    } else {
        format!("{} KiB", (b / KIB).max(1))
    }
}

/// Draws a crisp procedural 30x30 Aero-style SSD, HDD, or CD-ROM icon onto `canvas`.
fn draw_drive_icon(canvas: &mut Canvas<'_>, rect: Rect, bus: StorageBus, is_ssd: bool) {
    if matches!(bus, StorageBus::Satapi | StorageBus::Atapi) {
        let cx = rect.x + (rect.w as i32) / 2;
        let cy = rect.y + (rect.h as i32) / 2;
        let r = (rect.w.min(rect.h) / 2).saturating_sub(2);
        canvas.draw_circle_aa(cx, cy, r, 0xFFD8_E4F0);
        canvas.draw_circle_aa(cx, cy, r.saturating_sub(3), 0xFFB8_D2EC);
        canvas.draw_circle_aa(cx, cy, 4, 0xFFF4_F7FB);
        canvas.stroke_circle_aa(cx, cy, r, 0xFF6C_7E94);
        return;
    }

    let body = rect.inset(2, 4);
    if is_ssd {
        // Sleek cyan-trimmed SSD enclosure with activity LED
        canvas.fill_rounded_gradient_v(body, 3, 0xFF42_5872, 0xFF26_3648);
        canvas.stroke_rounded_rect(body, 3, 0xFF1A_2634);
        canvas.fill_rect(Rect::new(body.x + 4, body.y + 4, body.w.saturating_sub(8), 4), 0xFF3A_B8F8);
        canvas.fill_rect(Rect::new(body.right() - 7, body.bottom() - 6, 4, 3), 0xFF34_E874);
    } else {
        // Classic metallic silver HDD drive chassis with platter circle & green LED
        canvas.fill_rounded_gradient_v(body, 3, 0xFFE6_ECF4, 0xFFB4_C0CE);
        canvas.stroke_rounded_rect(body, 3, 0xFF64_7488);
        let cx = body.x + (body.w as i32) / 2;
        let cy = body.y + (body.h as i32) / 2 - 1;
        canvas.stroke_circle_aa(cx, cy, 6, 0xFF70_8298);
        canvas.draw_circle_aa(cx, cy, 2, 0xFF48_5A70);
        canvas.fill_rect(Rect::new(body.x + 3, body.bottom() - 5, body.w.saturating_sub(6), 2), 0xFF56_687C);
        canvas.fill_rect(Rect::new(body.right() - 6, body.bottom() - 5, 3, 2), 0xFF28_C85A);
    }
}

fn push_limited(target: &mut String, ch: char, max_chars: usize) {
    if target.chars().count() < max_chars {
        target.push(ch);
    }
}

fn build_license_lines<'a>(lang: Language, base_license: &'a str) -> Vec<&'a str> {
    match lang {
        Language::Korean => vec![
            "Astralis OS 1.0 소프트웨어 사용권 계약 (MIT / Apache-2.0)",
            "",
            base_license,
            "",
            "[주요 포함 구성 요소]",
            "• 64비트 순수 Rust 커널 (x86-64 HHDM 페이징, 선점형 멀티태스킹, SMP/APIC)",
            "• Windows Vista/7 Aero 글래스 데스크톱 (실시간 블러, 오로라 배경, Aero Snap)",
            "• 한국어 2벌식 IME 및 한/영 실시간 UI 언어 전환",
            "• UEFI (FAT32 ESP) + Legacy BIOS (GPT BIOS Boot) 하이브리드 듀얼 부트",
            "• 저널링(WAL) AstralisFS 네이티브 파일시스템 및 Ed25519 서명 A/B 자동 업데이트",
            "",
            "[면책 및 보증]",
            "본 소프트웨어는 교육, 연구 및 실험 목적을 포함해 자유롭게 배포 및 수정할 수 있으며,",
            "설치 전 중요한 디스크 데이터는 반드시 백업하시기 바랍니다.",
        ],
        Language::English => vec![
            "Astralis OS 1.0 Software License Terms (MIT / Apache-2.0)",
            "",
            base_license,
            "",
            "[Included Core Technologies]",
            "• 64-bit Pure Rust x86-64 kernel (HHDM paging, preemptive multitasking, APIC)",
            "• Windows Vista/7 Aero Glass desktop (real-time frosted blur, Aurora backdrop, Aero Snap)",
            "• Native Korean 2-Beolsik Hangul IME and live Korean/English language switching",
            "• Dual-boot UEFI (FAT32 ESP) + Legacy BIOS (GPT BIOS Boot) architecture",
            "• Write-Ahead Logged AstralisFS root filesystem & Ed25519-signed A/B atomic updates",
            "",
            "[Warranty Disclaimer]",
            "You may freely install, study, modify, and redistribute Astralis OS.",
            "Please back up any important disk data before formatting a storage drive.",
        ],
    }
}

/// Pure `no_std` UTF-8 / Korean-aware line wrapper using `FontRenderer::measure_str`.
fn wrap_paragraph_lines(
    paragraphs: &[&str],
    font: &FontRenderer<'_>,
    size_px: u16,
    max_width: u32,
) -> Vec<String> {
    let limit = max_width.max(40);
    let mut out = Vec::new();
    for &para in paragraphs {
        if para.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for ch in para.chars() {
            if ch == '\n' {
                out.push(core::mem::take(&mut cur));
                continue;
            }
            let mut probe = cur.clone();
            probe.push(ch);
            let (pw, _) = font.measure_str(size_px, &probe);
            if pw > limit && !cur.is_empty() {
                // Prefer breaking at the last ASCII space for clean English wrapping.
                if let Some(sp_idx) = cur.rfind(' ') {
                    if sp_idx > 0 {
                        let tail = cur[sp_idx + 1..].to_string();
                        cur.truncate(sp_idx);
                        out.push(cur);
                        cur = tail;
                        if ch != ' ' {
                            cur.push(ch);
                        }
                        continue;
                    }
                }
                out.push(core::mem::take(&mut cur));
                if ch != ' ' {
                    cur.push(ch);
                }
            } else {
                cur.push(ch);
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use astralis_abi::MouseButtons;

    fn click_rect(wiz: &mut AeroInstaller, r: Rect) -> InstallerAction {
        let cx = r.x + (r.w as i32) / 2;
        let cy = r.y + (r.h as i32) / 2;
        let _ = wiz.handle_input(InputEvent::MouseMove {
            x: cx,
            y: cy,
            dx: 0,
            dy: 0,
            absolute: true,
        });
        let _ = wiz.handle_input(InputEvent::MouseButton {
            buttons: MouseButtons {
                left: true,
                right: false,
                middle: false,
            },
            x: cx,
            y: cy,
        });
        wiz.handle_input(InputEvent::MouseButton {
            buttons: MouseButtons::default(),
            x: cx,
            y: cy,
        })
    }

    fn find_control_rect(wiz: &AeroInstaller, target: ControlId) -> Rect {
        wiz.controls_for_current_step()
            .into_iter()
            .find_map(|(id, r)| (id == target).then_some(r))
            .expect("expected control to exist in current step")
    }

    #[test]
    fn mouse_click_full_wizard_navigation_and_controls() {
        let disks = vec![
            StorageDeviceInfo {
                id: 0,
                name: String::from("sda"),
                model: String::from("VirtDisk SATA3"),
                bus: StorageBus::AhciSata,
                sector_size: 512,
                total_sectors: 20 * 1024 * 2048,
                is_ssd: true,
                link_speed: String::from("SATA 6.0 Gbps"),
                ..StorageDeviceInfo::default()
            },
            StorageDeviceInfo {
                id: 1,
                name: String::from("nvme0n1"),
                model: String::from("Astralis NVMe"),
                bus: StorageBus::Nvme,
                sector_size: 512,
                total_sectors: 64 * 1024 * 2048,
                is_ssd: true,
                ..StorageDeviceInfo::default()
            },
        ];

        let mut wiz = AeroInstaller::new(1280, 800, BootFirmware::LegacyBios, disks)
            .with_initial_step(InstallerStep::Language);

        // 1. Language step: click English, click UTC timezone, click status-bar lang toggle back to Korean, click Next.
        let r_en = find_control_rect(&wiz, ControlId::LangEnglish);
        click_rect(&mut wiz, r_en);
        assert_eq!(wiz.language(), Language::English);

        let r_tz1 = find_control_rect(&wiz, ControlId::TimezoneRow(1));
        click_rect(&mut wiz, r_tz1);
        assert_eq!(wiz.config().timezone, "UTC");

        let r_status_lang = find_control_rect(&wiz, ControlId::StatusLangToggle);
        click_rect(&mut wiz, r_status_lang);
        assert_eq!(wiz.language(), Language::Korean);

        let r_next = find_control_rect(&wiz, ControlId::LangNext);
        click_rect(&mut wiz, r_next);
        assert_eq!(wiz.step(), &InstallerStep::Welcome);

        // 2. Welcome step: Try Live Desktop button returns EnterLiveDesktop; Install Now advances to License.
        let r_live = find_control_rect(&wiz, ControlId::WelcomeTryLive);
        assert_eq!(click_rect(&mut wiz, r_live), InstallerAction::EnterLiveDesktop);

        let r_install_now = find_control_rect(&wiz, ControlId::WelcomeInstallNow);
        click_rect(&mut wiz, r_install_now);
        assert_eq!(wiz.step(), &InstallerStep::License);

        // 3. License step: Next disabled until checkbox clicked; check then advance to DiskSelect.
        let r_lic_next = find_control_rect(&wiz, ControlId::LicenseNext);
        click_rect(&mut wiz, r_lic_next);
        assert_eq!(wiz.step(), &InstallerStep::License);

        let r_chk = find_control_rect(&wiz, ControlId::LicenseCheckbox);
        click_rect(&mut wiz, r_chk);
        click_rect(&mut wiz, r_lic_next);
        assert_eq!(wiz.step(), &InstallerStep::DiskSelect);

        // 4. DiskSelect: click disk #1 (`nvme0n1`), click Format & Install -> BeginDiskInstall { disk_index: 1 }.
        let r_disk1 = find_control_rect(&wiz, ControlId::DiskRow(1));
        click_rect(&mut wiz, r_disk1);
        assert_eq!(wiz.selected_disk(), Some(1));

        let r_fmt = find_control_rect(&wiz, ControlId::DiskInstall);
        let begin_act = click_rect(&mut wiz, r_fmt);
        assert!(matches!(
            begin_act,
            InstallerAction::BeginDiskInstall { disk_index: 1, .. }
        ));
        assert_eq!(wiz.step(), &InstallerStep::Installing);

        // 5. OOBE: click all 6 theme swatches, IME toggle, Auto-Update checkbox, and Finish Setup!
        wiz.set_step(InstallerStep::Oobe);
        for (i, &expected_theme) in AeroThemeColor::ALL.iter().enumerate() {
            let sw = find_control_rect(&wiz, ControlId::OobeThemeSwatch(i));
            click_rect(&mut wiz, sw);
            assert_eq!(wiz.theme(), expected_theme);
        }

        let r_ime = find_control_rect(&wiz, ControlId::OobeImeToggle);
        let prev_ime = wiz.ime().mode();
        click_rect(&mut wiz, r_ime);
        assert_ne!(wiz.ime().mode(), prev_ime);

        let r_auto = find_control_rect(&wiz, ControlId::OobeAutoUpdateCheckbox);
        assert!(wiz.config().auto_update);
        click_rect(&mut wiz, r_auto);
        assert!(!wiz.config().auto_update);

        let r_finish = find_control_rect(&wiz, ControlId::OobeFinish);
        let save_act = click_rect(&mut wiz, r_finish);
        assert!(matches!(
            save_act,
            InstallerAction::SaveOobeConfig(ref c)
                if c.theme == AeroThemeColor::Ruby && !c.auto_update
        ));
        assert_eq!(wiz.step(), &InstallerStep::Complete);

        // 6. Complete: Restart, Continue Live, and Shut Down buttons all fire their exact actions!
        let r_restart = find_control_rect(&wiz, ControlId::CompleteRestart);
        assert_eq!(click_rect(&mut wiz, r_restart), InstallerAction::Reboot);
        let r_cont = find_control_rect(&wiz, ControlId::CompleteTryLive);
        assert_eq!(click_rect(&mut wiz, r_cont), InstallerAction::EnterLiveDesktop);
        let r_shut = find_control_rect(&wiz, ControlId::CompleteShutdown);
        assert_eq!(click_rect(&mut wiz, r_shut), InstallerAction::Shutdown);
    }

    #[test]
    fn format_capacity_pure_integer_units() {
        assert_eq!(format_capacity(512), "1 KiB");
        assert_eq!(format_capacity(64 * 1024 * 1024), "64 MiB");
        assert_eq!(format_capacity(128 * 1024 * 1024), "128 MiB");
        assert_eq!(format_capacity(20u64 * 1024 * 1024 * 1024), "20.0 GiB");
        assert_eq!(
            format_capacity(1536u64 * 1024 * 1024), // 1.5 GiB
            "1.5 GiB"
        );
    }
}
