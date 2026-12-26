//! Binary patch headers, memory layout constants, and A/B slot logic shared
//! between `mbr.bin`, `bios_stage.bin`, `tools/mkiso`, and `aero-installer`.
//!
//! # `BiosBootHeader` On-Disk Binary Layout (`bios_stage.bin`)
//!
//! Placed at fixed file offset **`0x0008`** (loaded at physical `0x7C08`),
//! immediately following an 8-byte 16-bit Real Mode far-jump stub:
//!
//! | File Offset | Struct Offset | Size | Field                 | Values / Notes                                   |
//! |-------------|---------------|------|-----------------------|--------------------------------------------------|
//! | `0x0008`    | `0x00`        | 4    | `magic`               | `b"ASTB"` (`[0x41, 0x53, 0x54, 0x42]`)           |
//! | `0x000C`    | `0x04`        | 2    | `version`             | `1` (little-endian `u16`)                        |
//! | `0x000E`    | `0x06`        | 2    | `sector_size`         | `2048` (El Torito ISO) or `512` (HDD/SSD)        |
//! | `0x0010`    | `0x08`        | 1    | `boot_mode`           | `1` = LiveInstaller, `2` = InstalledDisk, `3` = Recovery |
//! | `0x0011`    | `0x09`        | 1    | `active_slot`         | `0` = Slot A, `1` = Slot B                       |
//! | `0x0012`    | `0x0A`        | 1    | `pending_slot`        | `0xFF` = none, `0` = Slot A, `1` = Slot B        |
//! | `0x0013`    | `0x0B`        | 1    | `boot_attempts`       | Remaining watchdog attempts for `pending_slot`   |
//! | `0x0014`    | `0x0C`        | 8    | `slot_a_kernel_lba`   | Starting LBA (in `sector_size` units) of Slot A `KERNEL.ELF` |
//! | `0x001C`    | `0x14`        | 4    | `slot_a_kernel_bytes` | Exact byte length of Slot A `KERNEL.ELF`         |
//! | `0x0020`    | `0x18`        | 8    | `slot_a_initrd_lba`   | Starting LBA of Slot A `INITRD.IMG` (0 if none)  |
//! | `0x0028`    | `0x20`        | 4    | `slot_a_initrd_bytes` | Exact byte length of Slot A `INITRD.IMG` (0 if none) |
//! | `0x002C`    | `0x24`        | 8    | `slot_b_kernel_lba`   | Starting LBA of Slot B `KERNEL.ELF`              |
//! | `0x0034`    | `0x2C`        | 4    | `slot_b_kernel_bytes` | Exact byte length of Slot B `KERNEL.ELF`         |
//! | `0x0038`    | `0x30`        | 8    | `slot_b_initrd_lba`   | Starting LBA of Slot B `INITRD.IMG` (0 if none)  |
//! | `0x0040`    | `0x38`        | 4    | `slot_b_initrd_bytes` | Exact byte length of Slot B `INITRD.IMG` (0 if none) |
//!
//! Total `BiosBootHeader` size: **60 bytes (`0x3C`)**, ending at offset `0x0044`.
//!
//! # `MbrPatchHeader` On-Disk Binary Layout (`mbr.bin`)
//!
//! Placed at fixed file offset **`0x01A8`** (right before the 6-byte disk
//! signature at `0x01B8`, 64-byte partition table at `0x01BE..0x01FE`, and
//! `0x55AA` boot signature at `0x01FE`):
//!
//! | File Offset | Size | Field            | Default / Notes                                 |
//! |-------------|------|------------------|-------------------------------------------------|
//! | `0x01A8`    | 4    | `magic`          | `b"AMBR"`                                       |
//! | `0x01AC`    | 8    | `stage2_lba`     | `34` (GPT BIOS Boot Partition start LBA)        |
//! | `0x01B4`    | 2    | `stage2_sectors` | `64` (512-byte sectors = 32 KiB max Stage 2)    |
//! | `0x01B6`    | 2    | `reserved`       | `0`                                             |

use astralis_abi::{BootMode, FramebufferInfo, PixelFormat, SLOT_A, SLOT_B};

/// Magic bytes identifying [`BiosBootHeader`] at offset `0x0008` in `bios_stage.bin`.
pub const BIOS_BOOT_HEADER_MAGIC: [u8; 4] = *b"ASTB";
/// Current [`BiosBootHeader`] format version.
pub const BIOS_BOOT_HEADER_VERSION: u16 = 1;
/// File offset of [`BiosBootHeader`] inside `bios_stage.bin`.
pub const BIOS_BOOT_HEADER_OFFSET: usize = 0x0008;
/// Exact byte size of [`BiosBootHeader`].
pub const BIOS_BOOT_HEADER_SIZE: usize = 60;

/// Sentinel value for `BiosBootHeader::pending_slot` indicating no update is pending.
pub const PENDING_SLOT_NONE: u8 = 0xFF;

/// Standard El Torito CD/DVD sector size in bytes.
pub const SECTOR_SIZE_ISO: u16 = 2048;
/// Standard HDD/SSD sector size in bytes.
pub const SECTOR_SIZE_HDD: u16 = 512;

// Exact file-offset helper constants for `tools/mkiso` and `aero-installer`.
pub const OFF_MAGIC: usize = BIOS_BOOT_HEADER_OFFSET + 0x00;
pub const OFF_VERSION: usize = BIOS_BOOT_HEADER_OFFSET + 0x04;
pub const OFF_SECTOR_SIZE: usize = BIOS_BOOT_HEADER_OFFSET + 0x06;
pub const OFF_BOOT_MODE: usize = BIOS_BOOT_HEADER_OFFSET + 0x08;
pub const OFF_ACTIVE_SLOT: usize = BIOS_BOOT_HEADER_OFFSET + 0x09;
pub const OFF_PENDING_SLOT: usize = BIOS_BOOT_HEADER_OFFSET + 0x0A;
pub const OFF_BOOT_ATTEMPTS: usize = BIOS_BOOT_HEADER_OFFSET + 0x0B;
pub const OFF_SLOT_A_KERNEL_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x0C;
pub const OFF_SLOT_A_KERNEL_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x14;
pub const OFF_SLOT_A_INITRD_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x18;
pub const OFF_SLOT_A_INITRD_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x20;
pub const OFF_SLOT_B_KERNEL_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x24;
pub const OFF_SLOT_B_KERNEL_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x2C;
pub const OFF_SLOT_B_INITRD_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x30;
pub const OFF_SLOT_B_INITRD_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x38;

/// Magic bytes identifying [`MbrPatchHeader`] at offset `0x01A8` in `mbr.bin`.
pub const MBR_PATCH_MAGIC: [u8; 4] = *b"AMBR";
/// File offset of [`MbrPatchHeader`] inside `mbr.bin`.
pub const MBR_PATCH_OFFSET: usize = 0x01A8;
/// File offset of `stage2_lba` (`u64` LE) inside `mbr.bin`.
pub const MBR_OFF_STAGE2_LBA: usize = MBR_PATCH_OFFSET + 0x04;
/// File offset of `stage2_sectors` (`u16` LE) inside `mbr.bin`.
pub const MBR_OFF_STAGE2_SECTORS: usize = MBR_PATCH_OFFSET + 0x0C;
/// Default GPT BIOS Boot Partition LBA loaded by `mbr.bin`.
pub const DEFAULT_STAGE2_LBA: u64 = 34;
/// Default number of 512-byte sectors read by `mbr.bin` (64 * 512 = 32 KiB).
pub const DEFAULT_STAGE2_SECTORS: u16 = 64;
/// MBR partition table byte range inside `mbr.bin`.
pub const MBR_PARTITION_TABLE_OFFSET: usize = 0x01BE;
/// MBR signature offset (`0x55`, `0xAA`).
pub const MBR_SIGNATURE_OFFSET: usize = 0x01FE;

// Physical addresses shared between Stage 1 assembly and Stage 2 Rust.
pub const STAGE1_LOAD_PHYS: u64 = 0x0000_7C00;
pub const STAGE1_HEADER_PHYS: u64 = STAGE1_LOAD_PHYS + BIOS_BOOT_HEADER_OFFSET as u64;
pub const STAGE1_HANDOFF_PHYS: u64 = 0x0000_4FE0;
pub const E820_COUNT_PHYS: u64 = 0x0000_4FF8;
pub const E820_BUFFER_PHYS: u64 = 0x0000_5000;
pub const E820_MAX_ENTRIES: usize = 85;
pub const VBE_MODE_INFO_PHYS: u64 = 0x0000_5800;
pub const DISK_BOUNCE_PHYS: u64 = 0x0001_0000;
pub const RAW_KERNEL_PHYS: u64 = 0x0020_0000;
pub const RAW_INITRD_PHYS: u64 = 0x0100_0000;

/// Patchable header embedded at offset `0x0008` in `bios_stage.bin`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct BiosBootHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub sector_size: u16,
    pub boot_mode: u8,
    pub active_slot: u8,
    pub pending_slot: u8,
    pub boot_attempts: u8,
    pub slot_a_kernel_lba: u64,
    pub slot_a_kernel_bytes: u32,
    pub slot_a_initrd_lba: u64,
    pub slot_a_initrd_bytes: u32,
    pub slot_b_kernel_lba: u64,
    pub slot_b_kernel_bytes: u32,
    pub slot_b_initrd_lba: u64,
    pub slot_b_initrd_bytes: u32,
}

impl BiosBootHeader {
    /// Default template header embedded in unpatched `bios_stage.bin`.
    pub const fn default_iso() -> Self {
        Self {
            magic: BIOS_BOOT_HEADER_MAGIC,
            version: BIOS_BOOT_HEADER_VERSION,
            sector_size: SECTOR_SIZE_ISO,
            boot_mode: BootMode::LiveInstaller as u8,
            active_slot: SLOT_A,
            pending_slot: PENDING_SLOT_NONE,
            boot_attempts: 0,
            slot_a_kernel_lba: 0,
            slot_a_kernel_bytes: 0,
            slot_a_initrd_lba: 0,
            slot_a_initrd_bytes: 0,
            slot_b_kernel_lba: 0,
            slot_b_kernel_bytes: 0,
            slot_b_initrd_lba: 0,
            slot_b_initrd_bytes: 0,
        }
    }

    /// Validates header magic and version.
    pub const fn is_valid(&self) -> bool {
        let m = self.magic;
        let v = self.version;
        m[0] == b'A'
            && m[1] == b'S'
            && m[2] == b'T'
            && m[3] == b'B'
            && v == BIOS_BOOT_HEADER_VERSION
    }

    /// Decodes the `boot_mode` field into [`astralis_abi::BootMode`].
    pub const fn decoded_boot_mode(&self) -> BootMode {
        match self.boot_mode {
            2 => BootMode::InstalledDisk,
            3 => BootMode::Recovery,
            _ => BootMode::LiveInstaller,
        }
    }

    /// Resolves `(selected_slot, fallback_triggered)` matching `BootSlotConfig::select_boot_slot`.
    pub const fn select_slot(&self) -> (u8, bool) {
        let active = if self.active_slot == SLOT_B {
            SLOT_B
        } else {
            SLOT_A
        };
        let pending = self.pending_slot;
        let attempts = self.boot_attempts;

        let (mut selected, mut fallback) = if pending == SLOT_A || pending == SLOT_B {
            if attempts > 0 {
                (pending, false)
            } else {
                (active, true)
            }
        } else {
            (active, false)
        };

        // Defensive fallback: if selected slot has zero kernel bytes, try the alternate slot.
        let sel_bytes = if selected == SLOT_B {
            self.slot_b_kernel_bytes
        } else {
            self.slot_a_kernel_bytes
        };
        if sel_bytes == 0 {
            let alt = if selected == SLOT_B { SLOT_A } else { SLOT_B };
            let alt_bytes = if alt == SLOT_B {
                self.slot_b_kernel_bytes
            } else {
                self.slot_a_kernel_bytes
            };
            if alt_bytes > 0 {
                selected = alt;
                fallback = true;
            }
        }

        (selected, fallback)
    }
}

/// Patchable parameter block embedded at offset `0x01A8` inside `mbr.bin`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct MbrPatchHeader {
    pub magic: [u8; 4],
    pub stage2_lba: u64,
    pub stage2_sectors: u16,
    pub reserved: u16,
}

impl MbrPatchHeader {
    pub const fn default_gpt() -> Self {
        Self {
            magic: MBR_PATCH_MAGIC,
            stage2_lba: DEFAULT_STAGE2_LBA,
            stage2_sectors: DEFAULT_STAGE2_SECTORS,
            reserved: 0,
        }
    }
}

/// Internal handoff structure populated by Stage 1 at physical `0x4FE0..0x5000`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Stage1Handoff {
    /// Physical `0x4FE0`: BIOS boot drive `DL` (low 8 bits).
    pub boot_drive: u32,
    /// Physical `0x4FE4`: Selected A/B slot (`0` = A, `1` = B).
    pub selected_slot: u8,
    /// Physical `0x4FE5`: Non-zero if watchdog rollback occurred.
    pub fallback_triggered: u8,
    /// Physical `0x4FE6`: Non-zero if `IA32_EFER.NXE` was enabled.
    pub nx_supported: u8,
    /// Physical `0x4FE7`: Reserved padding.
    pub _pad: u8,
    /// Physical `0x4FE8`: Byte length of loaded raw `KERNEL.ELF` at `0x0020_0000`.
    pub kernel_bytes: u64,
    /// Physical `0x4FF0`: Byte length of loaded `INITRD.IMG` at `0x0100_0000`.
    pub initrd_bytes: u64,
    /// Physical `0x4FF8`: Number of raw E820 entries written at `0x5000`.
    pub e820_count: u32,
    /// Physical `0x4FFC`: `1` if VBE linear framebuffer was initialized and stored at `0x5800`.
    pub vbe_valid: u32,
}

/// VBE 2.0/3.0 Mode Information Block (256 bytes) saved by Stage 1 at `0x5800`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct VbeModeInfo {
    pub attributes: u16,
    pub window_a: u8,
    pub window_b: u8,
    pub granularity: u16,
    pub window_size: u16,
    pub segment_a: u16,
    pub segment_b: u16,
    pub win_func_ptr: u32,
    pub pitch: u16,
    pub width: u16,
    pub height: u16,
    pub w_char: u8,
    pub y_char: u8,
    pub planes: u8,
    pub bpp: u8,
    pub banks: u8,
    pub memory_model: u8,
    pub bank_size: u8,
    pub image_pages: u8,
    pub reserved0: u8,
    pub red_mask_size: u8,
    pub red_field_pos: u8,
    pub green_mask_size: u8,
    pub green_field_pos: u8,
    pub blue_mask_size: u8,
    pub blue_field_pos: u8,
    pub rsvd_mask_size: u8,
    pub rsvd_field_pos: u8,
    pub direct_color_mode_info: u8,
    pub framebuffer: u32,
    pub reserved1: u32,
    pub reserved2: u16,
    pub lin_bytes_per_scan_line: u16,
    pub _rest: [u8; 204],
}

impl VbeModeInfo {
    /// Converts a valid VBE 32bpp mode info block into an [`astralis_abi::FramebufferInfo`].
    pub fn to_framebuffer_info(&self, hhdm_offset: u64) -> FramebufferInfo {
        let phys = self.framebuffer as u64;
        let width = self.width as u32;
        let height = self.height as u32;
        let bpp = self.bpp as u32;
        if phys == 0 || width == 0 || height == 0 || bpp < 24 {
            return FramebufferInfo::empty();
        }

        let bytes_per_pixel = (bpp / 8).max(1);
        let pitch_bytes = if self.pitch != 0 {
            self.pitch as u32
        } else if self.lin_bytes_per_scan_line != 0 {
            self.lin_bytes_per_scan_line as u32
        } else {
            width.saturating_mul(bytes_per_pixel)
        };
        let stride = (pitch_bytes / bytes_per_pixel).max(width);
        let size = (pitch_bytes as usize).saturating_mul(height as usize);

        let format = if self.red_field_pos == 0 && self.blue_field_pos == 16 {
            PixelFormat::Rgb8888
        } else {
            PixelFormat::Bgr8888
        };

        FramebufferInfo {
            phys_addr: phys,
            virt_addr: hhdm_offset.wrapping_add(phys),
            size,
            width,
            height,
            stride,
            bpp,
            format,
        }
    }
}

const _: () = {
    assert!(core::mem::size_of::<BiosBootHeader>() == BIOS_BOOT_HEADER_SIZE);
    assert!(core::mem::size_of::<MbrPatchHeader>() == 16);
    assert!(core::mem::size_of::<Stage1Handoff>() == 32);
    assert!(core::mem::size_of::<VbeModeInfo>() == 256);
};
