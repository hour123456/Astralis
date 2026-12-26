//! Shared Hardware Abstraction Layer (HAL) traits, device descriptors, input events,
//! UI theme/language enums, and signed auto-updater contracts for Astralis OS.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::boot::{BootFirmware, BootMode, FramebufferInfo};

/// Common error type for HAL device operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HalError {
    IoError,
    InvalidParam,
    OutOfBounds,
    NotSupported,
    Busy,
    Timeout,
    NoDevice,
    MediaChanged,
    ReadOnly,
    BufferTooSmall,
    NotInitialized,
}

impl fmt::Display for HalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IoError => write!(f, "hardware I/O error"),
            Self::InvalidParam => write!(f, "invalid parameter"),
            Self::OutOfBounds => write!(f, "address or sector out of bounds"),
            Self::NotSupported => write!(f, "operation not supported by device"),
            Self::Busy => write!(f, "device is busy"),
            Self::Timeout => write!(f, "hardware operation timed out"),
            Self::NoDevice => write!(f, "no matching device present"),
            Self::MediaChanged => write!(f, "removable media changed"),
            Self::ReadOnly => write!(f, "device or media is read-only"),
            Self::BufferTooSmall => write!(f, "provided buffer is too small"),
            Self::NotInitialized => write!(f, "device driver not initialized"),
        }
    }
}

/// Supported UI languages for Astralis OS (live-switchable between Korean and English).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    Korean = 0,
    English = 1,
}

impl Language {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Korean => "ko",
            Self::English => "en",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Korean => "한국어",
            Self::English => "English",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Korean => "한",
            Self::English => "EN",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Korean => Self::English,
            Self::English => Self::Korean,
        }
    }

    pub const fn from_u8(val: u8) -> Self {
        if val == 1 {
            Self::English
        } else {
            Self::Korean
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ko" | "kr" | "ko-kr" | "ko_kr" | "korean" | "0" => Some(Self::Korean),
            "en" | "us" | "en-us" | "en_us" | "english" | "1" => Some(Self::English),
            _ => None,
        }
    }
}

/// Windows Vista / Windows 7 Aero Glass tint presets.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AeroThemeColor {
    #[default]
    Sky = 0,
    Frost = 1,
    Aurora = 2,
    Graphite = 3,
    Emerald = 4,
    Ruby = 5,
}

impl AeroThemeColor {
    pub const ALL: [Self; 6] = [
        Self::Sky,
        Self::Frost,
        Self::Aurora,
        Self::Graphite,
        Self::Emerald,
        Self::Ruby,
    ];

    /// Semi-transparent ARGB tint (`0xAARRGGBB`) blended onto frosted glass window chrome.
    pub const fn tint_argb(self) -> u32 {
        match self {
            Self::Sky => 0x8845_94D6,
            Self::Frost => 0x78C8_DEEE,
            Self::Aurora => 0x882E_A8B8,
            Self::Graphite => 0x9838_424E,
            Self::Emerald => 0x8824_9B6E,
            Self::Ruby => 0x88B8_3646,
        }
    }

    /// Solid RGB accent (`0x00RRGGBB`) for highlights, selection bars, and progress meters.
    pub const fn accent_rgb(self) -> u32 {
        match self {
            Self::Sky => 0x0033_99FF,
            Self::Frost => 0x0074_B8E8,
            Self::Aurora => 0x001E_C6C8,
            Self::Graphite => 0x0064_748B,
            Self::Emerald => 0x001D_B974,
            Self::Ruby => 0x00E0_4858,
        }
    }

    pub const fn name(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Sky, Language::Korean) => "스카이 블루",
            (Self::Sky, Language::English) => "Sky",
            (Self::Frost, Language::Korean) => "프로스트",
            (Self::Frost, Language::English) => "Frost",
            (Self::Aurora, Language::Korean) => "오로라",
            (Self::Aurora, Language::English) => "Aurora",
            (Self::Graphite, Language::Korean) => "그래파이트",
            (Self::Graphite, Language::English) => "Graphite",
            (Self::Emerald, Language::Korean) => "에메랄드",
            (Self::Emerald, Language::English) => "Emerald",
            (Self::Ruby, Language::Korean) => "루비",
            (Self::Ruby, Language::English) => "Ruby",
        }
    }
}

/// Real-time wall-clock calendar timestamp sourced from CMOS RTC / system timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Day of week (`0` = Sunday .. `6` = Saturday).
    pub weekday: u8,
    /// UTC offset in minutes (e.g. `+540` for KST, `0` for UTC).
    pub tz_offset_minutes: i16,
}

impl Default for SystemTime {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            weekday: 4,
            tz_offset_minutes: 540,
        }
    }
}

impl SystemTime {
    pub fn format_iso(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    pub fn format_clock(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    pub fn format_date(&self, lang: Language) -> String {
        match lang {
            Language::Korean => format!("{:04}년 {:02}월 {:02}일", self.year, self.month, self.day),
            Language::English => format!("{:04}-{:02}-{:02}", self.year, self.month, self.day),
        }
    }
}

// ============================================================================
// Storage HAL
// ============================================================================

/// Storage interconnect/controller bus type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StorageBus {
    AhciSata,
    Satapi,
    Nvme,
    IdeAta,
    Atapi,
    VirtIo,
    RamDisk,
    #[default]
    Unknown,
}

impl StorageBus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AhciSata => "SATA (AHCI)",
            Self::Satapi => "SATAPI CD-ROM",
            Self::Nvme => "NVMe PCIe",
            Self::IdeAta => "IDE/ATA",
            Self::Atapi => "ATAPI CD-ROM",
            Self::VirtIo => "VirtIO-Blk",
            Self::RamDisk => "RAM Disk",
            Self::Unknown => "Unknown",
        }
    }
}

/// Static and runtime metadata for a detected storage device.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageDeviceInfo {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub serial: String,
    pub bus: StorageBus,
    pub sector_size: u32,
    pub total_sectors: u64,
    pub read_only: bool,
    pub removable: bool,
    pub is_ssd: bool,
    pub link_speed: String,
}

impl StorageDeviceInfo {
    pub const fn capacity_bytes(&self) -> u64 {
        self.total_sectors.saturating_mul(self.sector_size as u64)
    }

    pub const fn capacity_mib(&self) -> u64 {
        self.capacity_bytes() / (1024 * 1024)
    }

    pub const fn capacity_gib(&self) -> u64 {
        self.capacity_bytes() / (1024 * 1024 * 1024)
    }
}

/// Core block storage trait implemented by AHCI, SATAPI, NVMe, IDE/ATA, and partition slices.
pub trait BlockDevice: Send {
    fn info(&self) -> StorageDeviceInfo;

    fn sector_size(&self) -> usize {
        512
    }

    fn sector_count(&self) -> u64;

    /// Reads one or more contiguous sectors starting at `lba` into `buf`.
    /// `buf.len()` must be a multiple of `self.sector_size()`.
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError>;

    /// Writes one or more contiguous sectors starting at `lba` from `buf`.
    /// `buf.len()` must be a multiple of `self.sector_size()`.
    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError>;

    /// Flushes any volatile drive write caches to persistent storage.
    fn flush(&mut self) -> Result<(), HalError> {
        Ok(())
    }

    fn is_read_only(&self) -> bool {
        false
    }
}

// ============================================================================
// GPU / Display HAL
// ============================================================================

/// A display video mode (resolution, bit depth, refresh rate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub refresh_hz: u32,
}

impl DisplayMode {
    pub const fn new(width: u32, height: u32, bpp: u32, refresh_hz: u32) -> Self {
        Self {
            width,
            height,
            bpp,
            refresh_hz,
        }
    }
}

/// Rectangular damaged screen region for dirty-rect presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl DirtyRect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Telemetry and identification metadata for a GPU / display controller.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GpuDeviceInfo {
    pub vendor_id: u16,
    pub device_id: u16,
    pub vendor_name: String,
    pub model_name: String,
    pub architecture: String,
    pub driver_name: String,
    pub vram_bytes: u64,
    pub bar0_phys: u64,
    pub vram_phys: u64,
    pub pat_wc_enabled: bool,
    pub current_mode: DisplayMode,
    pub hw_cursor_supported: bool,
    pub dirty_rect_supported: bool,
}

/// Unified display adapter trait implemented by GOP/VBE, VMware SVGA II, Bochs BGA,
/// and vendor PCIe GPU modules.
pub trait DisplayAdapter: Send {
    fn info(&self) -> GpuDeviceInfo;
    fn current_mode(&self) -> DisplayMode;
    fn supported_modes(&self) -> Vec<DisplayMode>;
    fn set_mode(&mut self, width: u32, height: u32) -> Result<DisplayMode, HalError>;
    fn framebuffer_info(&self) -> FramebufferInfo;

    /// Presents a rectangular region of `0xAARRGGBB` pixels from a backbuffer with stride `src_stride` (pixels).
    fn present_rect(&mut self, rect: DirtyRect, pixels: &[u32], src_stride: usize) -> Result<(), HalError>;

    /// Presents the entire screen surface.
    fn present_full(&mut self, pixels: &[u32], src_stride: usize) -> Result<(), HalError> {
        let mode = self.current_mode();
        self.present_rect(DirtyRect::new(0, 0, mode.width, mode.height), pixels, src_stride)
    }

    /// Updates optional hardware cursor position and visibility.
    fn set_cursor_pos(&mut self, _x: i32, _y: i32, _visible: bool) -> Result<(), HalError> {
        Ok(())
    }
}

// ============================================================================
// Network HAL
// ============================================================================

/// Metadata and link status for a network interface controller.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetDeviceInfo {
    pub name: String,
    pub driver_name: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub mac: [u8; 6],
    pub link_up: bool,
    pub speed_mbps: u32,
    pub ipv4_addr: Option<[u8; 4]>,
    pub subnet_mask: Option<[u8; 4]>,
    pub gateway: Option<[u8; 4]>,
    pub dns_server: Option<[u8; 4]>,
    pub tx_packets: u64,
    pub rx_packets: u64,
}

/// Raw Ethernet frame NIC trait implemented by Intel e1000/e1000e, Realtek RTL8168, and VMXNET3.
pub trait NetworkDevice: Send {
    fn info(&self) -> NetDeviceInfo;
    fn mac_address(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn send_frame(&mut self, frame: &[u8]) -> Result<(), HalError>;
    fn recv_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, HalError>;
}

// ============================================================================
// Audio HAL
// ============================================================================

/// Metadata for a detected audio device / HDA codec.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub codec_name: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub muted: bool,
    pub volume_percent: u8,
}

/// Audio playback trait implemented by Intel HD Audio and fallback tone generators.
pub trait AudioDevice: Send {
    fn info(&self) -> AudioDeviceInfo;
    fn play_pcm_i16(&mut self, samples: &[i16], sample_rate_hz: u32, channels: u8) -> Result<(), HalError>;
    fn play_tone(&mut self, freq_hz: u32, duration_ms: u32) -> Result<(), HalError>;
    fn set_volume(&mut self, percent: u8) -> Result<(), HalError>;
    fn set_muted(&mut self, muted: bool) -> Result<(), HalError>;
}

// ============================================================================
// System Hardware Inventory (Device Manager / Task Manager / Shell)
// ============================================================================

/// Detailed x86-64 CPU capabilities and topology collected via CPUID & MSRs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CpuInfo {
    pub vendor: String,
    pub brand: String,
    pub family: u16,
    pub model: u16,
    pub stepping: u8,
    pub physical_cores: u16,
    pub logical_cores: u16,
    pub base_freq_mhz: u32,
    pub tsc_freq_mhz: u32,
    pub has_sse42: bool,
    pub has_avx: bool,
    pub has_avx2: bool,
    pub has_aes_ni: bool,
    pub has_x2apic: bool,
    pub has_pat: bool,
    pub has_smep: bool,
    pub has_nx: bool,
    pub temperature_celsius: Option<i16>,
}

/// Physical DDR3/DDR4/DDR5 DIMM slot specification decoded from SMBIOS Type 17.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemoryDimmInfo {
    pub slot_locator: String,
    pub memory_type: String,
    pub size_mib: u64,
    pub speed_mts: u32,
    pub manufacturer: String,
    pub part_number: String,
}

/// Live physical and kernel heap memory usage metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryStats {
    pub total_bytes: u64,
    pub usable_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub kernel_heap_used: u64,
    pub kernel_heap_total: u64,
    pub page_size: u64,
}

/// Summary of a discovered PCI / PCIe function.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PciDeviceSummary {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub revision: u8,
    pub irq_line: u8,
    pub description: String,
    pub driver_bound: Option<String>,
}

/// Unified hardware inventory shared across kernel, installer, Device Manager, Task Manager, and Shell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HardwareInventory {
    pub firmware: Option<BootFirmware>,
    pub boot_mode: Option<BootMode>,
    pub motherboard_chipset: String,
    pub hypervisor: Option<String>,
    pub cpu: CpuInfo,
    pub memory_stats: MemoryStats,
    pub dimms: Vec<MemoryDimmInfo>,
    pub gpus: Vec<GpuDeviceInfo>,
    pub storage_devices: Vec<StorageDeviceInfo>,
    pub net_devices: Vec<NetDeviceInfo>,
    pub audio_devices: Vec<AudioDeviceInfo>,
    pub pci_devices: Vec<PciDeviceSummary>,
}

// ============================================================================
// Input Events
// ============================================================================

/// Active keyboard modifier state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

/// Active mouse button bitfield.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseButtons {
    pub left: bool,
    pub right: bool,
    pub middle: bool,
}

/// Hardware-independent keyboard scancode abstraction (includes Korean Hangul/Hanja keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Escape,
    Tab,
    CapsLock,
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
    LeftSuper,
    RightSuper,
    Space,
    Enter,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Quote,
    Grave,
    Comma,
    Period,
    Slash,
    PrintScreen,
    ScrollLock,
    Pause,
    /// Korean/English IME toggle key (PS/2 `0xF2` / Right Alt / Hangul key).
    HangulToggle,
    /// Korean Hanja conversion key (PS/2 `0xF1` / Right Ctrl).
    Hanja,
    Unknown(u16),
}

/// Input event stream delivered from PS/2, USB HID, and VMware `vmmouse` to the Aero UI layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    KeyDown {
        code: KeyCode,
        ch: Option<char>,
        modifiers: Modifiers,
    },
    KeyUp {
        code: KeyCode,
        modifiers: Modifiers,
    },
    MouseMove {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        absolute: bool,
    },
    MouseButton {
        buttons: MouseButtons,
        x: i32,
        y: i32,
    },
    MouseScroll {
        delta_y: i32,
        x: i32,
        y: i32,
    },
    Tick {
        uptime_ms: u64,
    },
}

// ============================================================================
// System Actions & Signed Auto-Updater Contracts
// ============================================================================

/// High-level actions emitted by UI shells (`aero-installer`, `aero-desktop`, `aero-apps`)
/// back to the kernel orchestration loop.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SystemAction {
    #[default]
    None,
    Shutdown,
    Reboot,
    RebootToInstalledDisk,
    LaunchLiveDesktop,
    SwitchLanguage(Language),
    ChangeTheme(AeroThemeColor),
    SetBlurStrength(u8),
    ChangeResolution { width: u32, height: u32 },
    CheckForUpdates,
    ApplyUpdate,
    ConfirmBootSlot,
    OpenApp(String),
}

/// Signed release manifest fetched via HTTP or loaded from an offline `.aupd` package.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateManifest {
    pub version: String,
    pub channel: String,
    pub release_date: String,
    pub release_notes_ko: String,
    pub release_notes_en: String,
    pub package_url: String,
    pub package_size: u64,
    /// Lowercase hex SHA-256 digest of the update payload.
    pub sha256_hex: String,
    /// Lowercase hex 64-byte Ed25519 signature over the canonical payload/manifest digest.
    pub signature_hex: String,
    pub min_compatible_version: String,
}

/// Live state machine status for the Astralis A/B automatic updater.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current_version: String,
    },
    Available(UpdateManifest),
    Downloading {
        progress_percent: u8,
    },
    Verifying,
    StagingToSlot {
        target_slot: u8,
        progress_percent: u8,
    },
    ReadyToReboot {
        target_slot: u8,
        new_version: String,
    },
    Failed(String),
}
