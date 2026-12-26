//! Bootloader-to-kernel ABI contract (`BootInfo`) and A/B slot `BOOT.CFG` parser/serializer.

use alloc::format;
use alloc::string::{String, ToString};
use core::fmt;

use crate::hal::Language;

/// Magic value `"ASTRALIS"` in big-endian ASCII (`0x4153_5452_414C_4953`).
pub const BOOT_INFO_MAGIC: u64 = 0x4153_5452_414C_4953u64;

/// Current ABI version for [`BootInfo`].
pub const BOOT_INFO_VERSION: u32 = 1;

/// Default Higher-Half Direct Map (HHDM) base offset for x86_64 physical memory access.
pub const DEFAULT_HHDM_OFFSET: u64 = 0xFFFF_8000_0000_0000;

/// Default virtual base address for the higher-half kernel ELF image.
pub const KERNEL_VIRT_BASE: u64 = 0xFFFF_FFFF_8000_0000;

/// Identifier for A/B boot slot A.
pub const SLOT_A: u8 = 0;

/// Identifier for A/B boot slot B.
pub const SLOT_B: u8 = 1;

/// Firmware environment that launched the Astralis bootloader.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootFirmware {
    Uefi = 1,
    LegacyBios = 2,
}

impl BootFirmware {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Uefi => "UEFI",
            Self::LegacyBios => "Legacy BIOS",
        }
    }
}

/// Requested operating mode passed from bootloader/BOOT.CFG to the kernel.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootMode {
    #[default]
    LiveInstaller = 1,
    InstalledDisk = 2,
    Recovery = 3,
}

impl BootMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LiveInstaller => "live_installer",
            Self::InstalledDisk => "installed_disk",
            Self::Recovery => "recovery",
        }
    }

    pub fn from_config_str(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "1" | "live" | "installer" | "live_installer" => Some(Self::LiveInstaller),
            "2" | "disk" | "installed" | "installed_disk" | "normal" => Some(Self::InstalledDisk),
            "3" | "recovery" | "safe" => Some(Self::Recovery),
            _ => None,
        }
    }
}

/// Linear framebuffer pixel channel ordering.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PixelFormat {
    /// 32-bit B, G, R, X byte order (`0x00RRGGBB` on little-endian x86_64; standard GOP/VBE).
    #[default]
    Bgr8888 = 0,
    /// 32-bit R, G, B, X byte order (`0x00BBGGRR` on little-endian x86_64).
    Rgb8888 = 1,
}

/// Linear framebuffer descriptor provided by UEFI GOP or Legacy BIOS VBE.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramebufferInfo {
    /// Physical base address of linear video memory.
    pub phys_addr: u64,
    /// Virtual address mapped by bootloader/kernel (0 if not yet mapped).
    pub virt_addr: u64,
    /// Total framebuffer byte size.
    pub size: usize,
    /// Active horizontal resolution in pixels.
    pub width: u32,
    /// Active vertical resolution in pixels.
    pub height: u32,
    /// Scanline stride in pixels (`>= width`).
    pub stride: u32,
    /// Bits per pixel (typically 32).
    pub bpp: u32,
    /// Channel ordering of pixels in memory.
    pub format: PixelFormat,
}

impl FramebufferInfo {
    pub const fn empty() -> Self {
        Self {
            phys_addr: 0,
            virt_addr: 0,
            size: 0,
            width: 0,
            height: 0,
            stride: 0,
            bpp: 0,
            format: PixelFormat::Bgr8888,
        }
    }

    /// Returns scanline pitch in bytes.
    pub const fn pitch_bytes(&self) -> usize {
        (self.stride as usize) * ((self.bpp as usize) / 8)
    }

    /// Returns `true` if the framebuffer describes a usable non-zero 32bpp display surface.
    pub const fn is_valid(&self) -> bool {
        self.phys_addr != 0 && self.width > 0 && self.height > 0 && self.stride >= self.width && self.bpp >= 24
    }
}

impl Default for FramebufferInfo {
    fn default() -> Self {
        Self::empty()
    }
}

/// Physical memory region classification normalized from UEFI MemoryMap or BIOS E820.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    Usable = 1,
    Reserved = 2,
    AcpiReclaimable = 3,
    AcpiNvs = 4,
    BadMemory = 5,
    BootloaderReclaimable = 6,
    KernelAndModules = 7,
    Framebuffer = 8,
}

/// A single contiguous physical memory region entry in the boot memory map.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRegion {
    pub base: u64,
    pub length: u64,
    pub kind: MemoryKind,
    pub _reserved: u32,
}

impl MemoryRegion {
    pub const fn new(base: u64, length: u64, kind: MemoryKind) -> Self {
        Self {
            base,
            length,
            kind,
            _reserved: 0,
        }
    }

    /// Exclusive ending physical address (`base + length`, saturating).
    pub const fn end(&self) -> u64 {
        self.base.saturating_add(self.length)
    }

    /// Returns `true` if general-purpose frames may be allocated from this region.
    pub const fn is_usable(&self) -> bool {
        matches!(self.kind, MemoryKind::Usable)
    }
}

/// Unified `#[repr(C)]` boot handoff block passed by both `boot-uefi` and `boot-bios`
/// to `astralis-kernel` (`extern "C" fn _start(boot_info: *const BootInfo) -> !`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootInfo {
    /// Must equal [`BOOT_INFO_MAGIC`].
    pub magic: u64,
    /// ABI version (must equal [`BOOT_INFO_VERSION`]).
    pub version: u32,
    /// Boot firmware type (UEFI or Legacy BIOS).
    pub firmware: BootFirmware,
    /// Boot mode (LiveInstaller, InstalledDisk, or Recovery).
    pub boot_mode: BootMode,
    /// Active A/B slot booted (`0` = Slot A, `1` = Slot B).
    pub active_slot: u8,
    /// `true` if the bootloader watchdog rolled back from a failed pending update slot.
    pub fallback_triggered: bool,
    /// Default UI language (`0` = Korean, `1` = English).
    pub default_lang: u8,
    pub _pad0: u8,
    /// Primary linear framebuffer handed off by GOP or VBE.
    pub framebuffer: FramebufferInfo,
    /// Pointer (physical or HHDM-accessible virtual address) to [`MemoryRegion`] array.
    pub memory_map_ptr: u64,
    /// Number of [`MemoryRegion`] entries in the array.
    pub memory_map_len: usize,
    /// Physical address of ACPI RSDP (0 if unavailable).
    pub acpi_rsdp_phys: u64,
    /// Physical address of SMBIOS 2.1/3.0 Entry Point Structure (0 if unavailable).
    pub smbios_eps_phys: u64,
    /// Physical address of loaded `INITRD.IMG` payload (0 if unavailable).
    pub initrd_phys: u64,
    /// Byte size of `INITRD.IMG`.
    pub initrd_len: usize,
    /// Higher-Half Direct Map virtual offset added to physical addresses.
    pub hhdm_offset: u64,
    /// Physical load base address of the kernel ELF image.
    pub kernel_phys_base: u64,
    /// Total byte span of loaded kernel segments.
    pub kernel_size: usize,
    /// BIOS boot drive number (e.g. `0x80`) or UEFI media identifier.
    pub boot_drive_id: u32,
    pub _reserved: u32,
}

impl BootInfo {
    /// Creates a zeroed `BootInfo` pre-populated with valid magic, version, and HHDM offset.
    pub const fn empty(firmware: BootFirmware) -> Self {
        Self {
            magic: BOOT_INFO_MAGIC,
            version: BOOT_INFO_VERSION,
            firmware,
            boot_mode: BootMode::LiveInstaller,
            active_slot: SLOT_A,
            fallback_triggered: false,
            default_lang: 0,
            _pad0: 0,
            framebuffer: FramebufferInfo::empty(),
            memory_map_ptr: 0,
            memory_map_len: 0,
            acpi_rsdp_phys: 0,
            smbios_eps_phys: 0,
            initrd_phys: 0,
            initrd_len: 0,
            hhdm_offset: DEFAULT_HHDM_OFFSET,
            kernel_phys_base: 0,
            kernel_size: 0,
            boot_drive_id: 0,
            _reserved: 0,
        }
    }

    /// Validates the ABI magic and version.
    pub const fn is_valid(&self) -> bool {
        self.magic == BOOT_INFO_MAGIC && self.version == BOOT_INFO_VERSION
    }

    /// Decodes the default UI language field.
    pub const fn language(&self) -> Language {
        Language::from_u8(self.default_lang)
    }

    /// Returns the boot memory map slice.
    ///
    /// # Safety
    /// Caller must ensure `memory_map_ptr` points to a valid, properly mapped array of
    /// `memory_map_len` [`MemoryRegion`] elements for the returned lifetime.
    pub unsafe fn memory_regions(&self) -> &[MemoryRegion] {
        if self.memory_map_ptr == 0 || self.memory_map_len == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(self.memory_map_ptr as *const MemoryRegion, self.memory_map_len)
        }
    }
}

/// Errors encountered while parsing `ASTRALIS/BOOT.CFG`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootConfigError {
    InvalidLine(usize),
    InvalidSlot(String),
    InvalidBootAttempts(String),
    InvalidBootMode(String),
    InvalidLanguage(String),
}

impl fmt::Display for BootConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLine(line) => write!(f, "malformed BOOT.CFG syntax at line {line}"),
            Self::InvalidSlot(v) => write!(f, "invalid boot slot value: '{v}'"),
            Self::InvalidBootAttempts(v) => write!(f, "invalid boot_attempts integer: '{v}'"),
            Self::InvalidBootMode(v) => write!(f, "invalid boot_mode value: '{v}'"),
            Self::InvalidLanguage(v) => write!(f, "invalid default_lang value: '{v}'"),
        }
    }
}

/// Parsed representation of `/ASTRALIS/BOOT.CFG` controlling A/B atomic updates and rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootSlotConfig {
    /// Confirmed healthy slot (`0` = Slot A, `1` = Slot B).
    pub active_slot: u8,
    /// Newly staged slot awaiting boot confirmation (`None` when no update is pending).
    pub pending_slot: Option<u8>,
    /// Remaining boot watchdog attempts for `pending_slot`.
    pub boot_attempts: u8,
    /// Semantic version string installed in Slot A.
    pub slot_a_version: String,
    /// Semantic version string installed in Slot B.
    pub slot_b_version: String,
    /// Boot mode (LiveInstaller, InstalledDisk, Recovery).
    pub boot_mode: BootMode,
    /// Default UI language (Korean or English).
    pub default_lang: Language,
}

impl Default for BootSlotConfig {
    fn default() -> Self {
        Self {
            active_slot: SLOT_A,
            pending_slot: None,
            boot_attempts: 0,
            slot_a_version: String::from("1.0.0"),
            slot_b_version: String::from("1.0.0"),
            boot_mode: BootMode::LiveInstaller,
            default_lang: Language::Korean,
        }
    }
}

impl BootSlotConfig {
    /// Parses a `KEY=VALUE` `BOOT.CFG` document.
    ///
    /// Unknown keys are safely ignored for forward compatibility, while invalid values
    /// for recognized keys return a [`BootConfigError`].
    pub fn parse(input: &str) -> Result<Self, BootConfigError> {
        let mut cfg = Self::default();

        for (idx, raw_line) in input.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                return Err(BootConfigError::InvalidLine(idx + 1));
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();

            match key.as_str() {
                "active_slot" => {
                    cfg.active_slot = parse_slot(val)
                        .ok_or_else(|| BootConfigError::InvalidSlot(val.to_string()))?;
                }
                "pending_slot" => {
                    let lower = val.to_ascii_lowercase();
                    if lower.is_empty() || lower == "none" || lower == "-" || lower == "null" {
                        cfg.pending_slot = None;
                    } else {
                        cfg.pending_slot = Some(
                            parse_slot(val)
                                .ok_or_else(|| BootConfigError::InvalidSlot(val.to_string()))?,
                        );
                    }
                }
                "boot_attempts" => {
                    cfg.boot_attempts = val
                        .parse::<u8>()
                        .map_err(|_| BootConfigError::InvalidBootAttempts(val.to_string()))?;
                }
                "slot_a_version" => {
                    cfg.slot_a_version = val.to_string();
                }
                "slot_b_version" => {
                    cfg.slot_b_version = val.to_string();
                }
                "boot_mode" => {
                    cfg.boot_mode = BootMode::from_config_str(val)
                        .ok_or_else(|| BootConfigError::InvalidBootMode(val.to_string()))?;
                }
                "default_lang" => {
                    cfg.default_lang = Language::from_code(val)
                        .ok_or_else(|| BootConfigError::InvalidLanguage(val.to_string()))?;
                }
                _ => {
                    // Forward-compatible: ignore unrecognized keys.
                }
            }
        }

        Ok(cfg)
    }

    /// Serializes this configuration into canonical `BOOT.CFG` text format.
    pub fn serialize(&self) -> String {
        let pending_str = match self.pending_slot {
            Some(slot) => slot_name(slot),
            None => "none",
        };
        format!(
            "# Astralis OS A/B Boot Configuration\n\
             active_slot={}\n\
             pending_slot={}\n\
             boot_attempts={}\n\
             slot_a_version={}\n\
             slot_b_version={}\n\
             boot_mode={}\n\
             default_lang={}\n",
            slot_name(self.active_slot),
            pending_str,
            self.boot_attempts,
            self.slot_a_version,
            self.slot_b_version,
            self.boot_mode.as_str(),
            self.default_lang.code(),
        )
    }

    /// Returns the inactive slot (`SLOT_B` if active is `SLOT_A`, else `SLOT_A`).
    pub const fn inactive_slot(&self) -> u8 {
        if self.active_slot == SLOT_A {
            SLOT_B
        } else {
            SLOT_A
        }
    }

    /// Returns the version string recorded for `slot`.
    pub fn version_for_slot(&self, slot: u8) -> &str {
        if slot == SLOT_B {
            &self.slot_b_version
        } else {
            &self.slot_a_version
        }
    }

    /// Stages a newly written update in `target_slot` with a boot attempt watchdog budget.
    pub fn stage_update(&mut self, target_slot: u8, new_version: &str, max_attempts: u8) {
        let normalized = if target_slot == SLOT_B { SLOT_B } else { SLOT_A };
        self.pending_slot = Some(normalized);
        self.boot_attempts = max_attempts.max(1);
        if normalized == SLOT_B {
            self.slot_b_version = new_version.to_string();
        } else {
            self.slot_a_version = new_version.to_string();
        }
    }

    /// Executes bootloader A/B slot selection and watchdog decrement.
    ///
    /// Returns `(selected_slot, fallback_triggered)`:
    /// - If `pending_slot` is set and `boot_attempts > 0`, decrements `boot_attempts` and
    ///   boots the pending slot (`fallback_triggered = false`).
    /// - If `pending_slot` is set and `boot_attempts == 0`, clears `pending_slot` and rolls
    ///   back to `active_slot` (`fallback_triggered = true`).
    /// - Otherwise boots `active_slot` (`fallback_triggered = false`).
    pub fn select_boot_slot(&mut self) -> (u8, bool) {
        if let Some(pending) = self.pending_slot {
            if self.boot_attempts > 0 {
                self.boot_attempts -= 1;
                (pending, false)
            } else {
                self.pending_slot = None;
                (self.active_slot, true)
            }
        } else {
            (self.active_slot, false)
        }
    }

    /// Confirms that `booted_slot` successfully reached a healthy kernel/desktop state.
    ///
    /// If `pending_slot == Some(booted_slot)`, promotes `booted_slot` to `active_slot` and
    /// clears `pending_slot` and `boot_attempts`. Returns `true` if a promotion occurred.
    pub fn confirm_boot(&mut self, booted_slot: u8) -> bool {
        if self.pending_slot == Some(booted_slot) {
            self.active_slot = booted_slot;
            self.pending_slot = None;
            self.boot_attempts = 0;
            true
        } else {
            false
        }
    }

    /// Returns the UEFI/FAT32 path for a given slot's kernel ELF image.
    pub const fn uefi_kernel_path(slot: u8) -> &'static str {
        if slot == SLOT_B {
            "\\ASTRALIS\\SLOT_B\\KERNEL.ELF"
        } else {
            "\\ASTRALIS\\SLOT_A\\KERNEL.ELF"
        }
    }

    /// Returns the VFS path for a given slot's kernel ELF image.
    pub const fn vfs_kernel_path(slot: u8) -> &'static str {
        if slot == SLOT_B {
            "/boot/ASTRALIS/SLOT_B/KERNEL.ELF"
        } else {
            "/boot/ASTRALIS/SLOT_A/KERNEL.ELF"
        }
    }
}

/// Converts a slot index (`0`/`1`) into its canonical label (`"A"`/`"B"`).
pub const fn slot_name(slot: u8) -> &'static str {
    if slot == SLOT_B {
        "B"
    } else {
        "A"
    }
}

fn parse_slot(s: &str) -> Option<u8> {
    match s.trim().to_ascii_uppercase().as_str() {
        "0" | "A" | "SLOT_A" => Some(SLOT_A),
        "1" | "B" | "SLOT_B" => Some(SLOT_B),
        _ => None,
    }
}
