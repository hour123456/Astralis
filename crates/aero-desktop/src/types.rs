//! Shared desktop application identifiers, live shell status contract, and desktop events.

use alloc::format;
use alloc::string::{String, ToString};
use aero_wm::{tr, Rect, TextKey, WindowId};
use astralis_abi::{AeroThemeColor, BootFirmware, InputEvent, Language, SystemTime};

/// Standard height of the glossy Windows 7 Aero Glass taskbar in pixels.
pub const TASKBAR_HEIGHT: u32 = 40;

/// Built-in core desktop applications launched and coordinated by the Aero Desktop shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopAppId {
    Explorer,
    Terminal,
    TaskManager,
    DeviceManager,
    ControlPanel,
    AutoUpdate,
    Notepad,
    Calculator,
}

impl DesktopAppId {
    /// Complete ordered list of all 8 core Astralis OS desktop applications.
    pub const ALL: [Self; 8] = [
        Self::Explorer,
        Self::Terminal,
        Self::TaskManager,
        Self::DeviceManager,
        Self::ControlPanel,
        Self::AutoUpdate,
        Self::Notepad,
        Self::Calculator,
    ];

    /// Default applications pinned to the Windows 7 Aero Quick Launch taskbar.
    pub const PINNED_TASKBAR: [Self; 5] = [
        Self::Explorer,
        Self::Terminal,
        Self::ControlPanel,
        Self::AutoUpdate,
        Self::Notepad,
    ];

    /// Stable machine-readable identifier passed to `WindowManager::create_window`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Explorer => "explorer",
            Self::Terminal => "terminal",
            Self::TaskManager => "taskmgr",
            Self::DeviceManager => "devmgr",
            Self::ControlPanel => "control_panel",
            Self::AutoUpdate => "auto_update",
            Self::Notepad => "notepad",
            Self::Calculator => "calculator",
        }
    }

    /// Localized display label for desktop icons, Start Menu items, and taskbar tooltips.
    pub const fn name(self, lang: Language) -> &'static str {
        match self {
            Self::Explorer => tr(lang, TextKey::DesktopExplorer),
            Self::Terminal => tr(lang, TextKey::DesktopTerminal),
            Self::TaskManager => tr(lang, TextKey::DesktopTaskManager),
            Self::DeviceManager => tr(lang, TextKey::DesktopDeviceManager),
            Self::ControlPanel => tr(lang, TextKey::DesktopControlPanel),
            Self::AutoUpdate => tr(lang, TextKey::DesktopUpdater),
            Self::Notepad => tr(lang, TextKey::DesktopNotepad),
            Self::Calculator => tr(lang, TextKey::DesktopCalculator),
        }
    }

    /// Localized default window titlebar text when launching this application.
    pub const fn window_title(self, lang: Language) -> &'static str {
        match self {
            Self::Explorer => tr(lang, TextKey::AppExplorerTitle),
            Self::Terminal => tr(lang, TextKey::AppTerminalTitle),
            Self::TaskManager => tr(lang, TextKey::AppTaskManagerTitle),
            Self::DeviceManager => tr(lang, TextKey::AppDeviceManagerTitle),
            Self::ControlPanel => tr(lang, TextKey::AppControlPanelTitle),
            Self::AutoUpdate => tr(lang, TextKey::UpdateTitle),
            Self::Notepad => tr(lang, TextKey::AppNotepadTitle),
            Self::Calculator => tr(lang, TextKey::AppCalculatorTitle),
        }
    }

    /// Recommended default window dimensions `(width, height)` in pixels.
    pub const fn default_window_size(self) -> (u32, u32) {
        match self {
            Self::Explorer => (760, 500),
            Self::Terminal => (720, 460),
            Self::TaskManager => (680, 480),
            Self::DeviceManager => (740, 500),
            Self::ControlPanel => (760, 520),
            Self::AutoUpdate => (720, 480),
            Self::Notepad => (640, 460),
            Self::Calculator => (340, 430),
        }
    }

    /// Bilingual search aliases matched live by the Start Menu search box.
    pub const fn search_keywords(self) -> &'static [&'static str] {
        match self {
            Self::Explorer => &[
                "파일 탐색기",
                "탐색기",
                "파일",
                "폴더",
                "컴퓨터",
                "문서",
                "file explorer",
                "explorer",
                "files",
                "folder",
                "computer",
                "documents",
            ],
            Self::Terminal => &[
                "터미널",
                "쉘",
                "셸",
                "명령 프롬프트",
                "콘솔",
                "terminal",
                "shell",
                "console",
                "cmd",
                "bash",
                "sh",
            ],
            Self::TaskManager => &[
                "작업 관리자",
                "프로세스",
                "성능",
                "cpu",
                "메모리",
                "task manager",
                "taskmgr",
                "process",
                "performance",
            ],
            Self::DeviceManager => &[
                "장치 관리자",
                "하드웨어",
                "드라이버",
                "장치",
                "pci",
                "gpu",
                "device manager",
                "devmgr",
                "hardware",
                "driver",
            ],
            Self::ControlPanel => &[
                "제어판",
                "설정",
                "개인 설정",
                "테마",
                "디스플레이",
                "언어",
                "control panel",
                "settings",
                "personalize",
                "theme",
                "aero",
                "display",
            ],
            Self::AutoUpdate => &[
                "시스템 업데이트",
                "자동 업데이트",
                "업데이트",
                "패치",
                "auto update",
                "system update",
                "astralis update",
                "updater",
                "update",
            ],
            Self::Notepad => &[
                "메모장",
                "편집기",
                "텍스트",
                "노트",
                "notepad",
                "editor",
                "text",
                "notes",
            ],
            Self::Calculator => &[
                "계산기",
                "계산",
                "수학",
                "calculator",
                "calc",
                "math",
            ],
        }
    }

    /// Returns `true` if `query` matches this application in either Korean or English
    /// (case-insensitive for ASCII characters). An empty/whitespace query matches all apps.
    pub fn matches_query(self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        let needle = to_ascii_lower(trimmed);
        if contains_ascii_ci(self.name(Language::Korean), &needle)
            || contains_ascii_ci(self.name(Language::English), &needle)
            || contains_ascii_ci(self.window_title(Language::Korean), &needle)
            || contains_ascii_ci(self.window_title(Language::English), &needle)
            || contains_ascii_ci(self.slug(), &needle)
        {
            return true;
        }
        for kw in self.search_keywords() {
            if contains_ascii_ci(kw, &needle) {
                return true;
            }
        }
        false
    }
}

/// Live system metadata displayed across the Login screen, Start Menu, Taskbar, and System Tray.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopStatusInfo {
    pub username: String,
    pub hostname: String,
    pub language: Language,
    pub ime_hangul: bool,
    pub net_connected: bool,
    pub net_ip: [u8; 4],
    pub update_available: Option<String>,
    pub firmware: BootFirmware,
    pub active_slot: u8,
    pub time: SystemTime,
    pub is_live_mode: bool,
}

impl Default for DesktopStatusInfo {
    fn default() -> Self {
        Self {
            username: "user".to_string(),
            hostname: "ASTRALIS-PC".to_string(),
            language: Language::Korean,
            ime_hangul: true,
            net_connected: false,
            net_ip: [0, 0, 0, 0],
            update_available: None,
            firmware: BootFirmware::Uefi,
            active_slot: 0,
            time: SystemTime::default(),
            is_live_mode: false,
        }
    }
}

impl DesktopStatusInfo {
    /// Formats `net_ip` as dotted IPv4 (`"a.b.c.d"`).
    pub fn format_ip(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.net_ip[0], self.net_ip[1], self.net_ip[2], self.net_ip[3]
        )
    }

    /// Formats `active_slot` as `"Slot A"` / `"Slot B"`.
    pub const fn active_slot_label(&self) -> &'static str {
        if self.active_slot == 0 {
            "Slot A"
        } else {
            "Slot B"
        }
    }
}

/// High-level shell events returned by [`crate::AeroDesktop::handle_input`] to the kernel loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopEvent {
    None,
    LaunchApp(DesktopAppId),
    WindowFocused(WindowId),
    WindowClosed(WindowId),
    ForwardToApp {
        win_id: WindowId,
        app: DesktopAppId,
        event: InputEvent,
        client_rect: Rect,
    },
    ToggleLanguage,
    ToggleIme,
    ChangeTheme(AeroThemeColor),
    OpenDesktopContextAction(DesktopAppId),
    Reboot,
    Shutdown,
    LoggedIn,
}

fn to_ascii_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let hay_lower = to_ascii_lower(haystack);
    hay_lower.contains(needle_lower)
}
