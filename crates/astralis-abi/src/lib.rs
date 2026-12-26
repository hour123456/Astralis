//! Astralis OS core ABI, boot protocol, ELF64 parser, HAL traits, and synchronization primitives.
//!
//! This crate has zero external dependencies and compiles for both bare-metal
//! (`x86_64-unknown-none`, `x86_64-unknown-uefi`) and Linux host test targets.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod boot;
pub mod elf;
pub mod hal;
pub mod sync;

pub use boot::{
    slot_name, BootConfigError, BootFirmware, BootInfo, BootMode, BootSlotConfig, FramebufferInfo,
    MemoryKind, MemoryRegion, PixelFormat, BOOT_INFO_MAGIC, BOOT_INFO_VERSION,
    DEFAULT_HHDM_OFFSET, KERNEL_VIRT_BASE, SLOT_A, SLOT_B,
};
pub use elf::{
    Elf64File, Elf64Header, Elf64LoadSegment, Elf64ProgramHeader, ElfError, LoadSegmentIter,
    ProgramHeaderIter, ELF64_HEADER_SIZE, ELF64_PHDR_SIZE, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC,
    EM_X86_64, ET_DYN, ET_EXEC, EV_CURRENT, PF_R, PF_W, PF_X, PT_DYNAMIC, PT_INTERP, PT_LOAD,
    PT_NOTE, PT_NULL, PT_PHDR, PT_TLS,
};
pub use hal::{
    AeroThemeColor, AudioDevice, AudioDeviceInfo, BlockDevice, CpuInfo, DirtyRect, DisplayAdapter,
    DisplayMode, GpuDeviceInfo, HalError, HardwareInventory, InputEvent, KeyCode, Language,
    MemoryDimmInfo, MemoryStats, Modifiers, MouseButtons, NetDeviceInfo, NetworkDevice,
    PciDeviceSummary, StorageBus, StorageDeviceInfo, SystemAction, SystemTime, UpdateManifest,
    UpdateStatus,
};
pub use sync::{SpinLock, SpinLockGuard};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn build_synthetic_elf64(entry: u64, segments: &[(u32, u32, u64, u64, &[u8], u64)]) -> Vec<u8> {
        let phoff = ELF64_HEADER_SIZE as u64;
        let phnum = segments.len() as u16;
        let mut data_offset = ELF64_HEADER_SIZE + segments.len() * ELF64_PHDR_SIZE;
        // Align payload start to 16 bytes for neatness
        data_offset = (data_offset + 15) & !15;

        let mut payload_offsets = Vec::with_capacity(segments.len());
        let mut cur = data_offset;
        for seg in segments {
            payload_offsets.push(cur);
            cur += seg.4.len();
        }

        let mut buf = vec![0u8; cur];
        // ELF header
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = EV_CURRENT;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        buf[20..24].copy_from_slice(&(EV_CURRENT as u32).to_le_bytes());
        buf[24..32].copy_from_slice(&entry.to_le_bytes());
        buf[32..40].copy_from_slice(&phoff.to_le_bytes());
        buf[52..54].copy_from_slice(&(ELF64_HEADER_SIZE as u16).to_le_bytes());
        buf[54..56].copy_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes());
        buf[56..58].copy_from_slice(&phnum.to_le_bytes());

        for (i, &(p_type, p_flags, vaddr, paddr, bytes, memsz)) in segments.iter().enumerate() {
            let off = ELF64_HEADER_SIZE + i * ELF64_PHDR_SIZE;
            let file_off = payload_offsets[i];
            buf[off..off + 4].copy_from_slice(&p_type.to_le_bytes());
            buf[off + 4..off + 8].copy_from_slice(&p_flags.to_le_bytes());
            buf[off + 8..off + 16].copy_from_slice(&(file_off as u64).to_le_bytes());
            buf[off + 16..off + 24].copy_from_slice(&vaddr.to_le_bytes());
            buf[off + 24..off + 32].copy_from_slice(&paddr.to_le_bytes());
            buf[off + 32..off + 40].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            buf[off + 40..off + 48].copy_from_slice(&memsz.to_le_bytes());
            buf[off + 48..off + 56].copy_from_slice(&0x1000u64.to_le_bytes());

            buf[file_off..file_off + bytes.len()].copy_from_slice(bytes);
        }

        buf
    }

    #[test]
    fn boot_info_defaults_and_magic() {
        let info = BootInfo::empty(BootFirmware::Uefi);
        assert_eq!(info.magic, BOOT_INFO_MAGIC);
        assert_eq!(info.magic, 0x4153_5452_414C_4953);
        assert!(info.is_valid());
        assert_eq!(info.firmware, BootFirmware::Uefi);
        assert_eq!(info.boot_mode, BootMode::LiveInstaller);
        assert_eq!(info.language(), Language::Korean);
        assert!(!info.framebuffer.is_valid());

        let mut fb = FramebufferInfo::empty();
        fb.phys_addr = 0xE000_0000;
        fb.width = 1280;
        fb.height = 800;
        fb.stride = 1280;
        fb.bpp = 32;
        assert!(fb.is_valid());
        assert_eq!(fb.pitch_bytes(), 1280 * 4);
    }

    #[test]
    fn boot_slot_config_roundtrip_and_parsing() {
        let raw = "\
            # Astralis Boot Config\r\n\
            active_slot = B\r\n\
            pending_slot = A\r\n\
            boot_attempts = 2\r\n\
            slot_a_version = 1.1.0\r\n\
            slot_b_version = 1.0.0\r\n\
            boot_mode = installed_disk\r\n\
            default_lang = en\r\n\
            future_unknown_key = ignored\r\n";

        let cfg = BootSlotConfig::parse(raw).expect("valid BOOT.CFG should parse");
        assert_eq!(cfg.active_slot, SLOT_B);
        assert_eq!(cfg.pending_slot, Some(SLOT_A));
        assert_eq!(cfg.boot_attempts, 2);
        assert_eq!(cfg.slot_a_version, "1.1.0");
        assert_eq!(cfg.slot_b_version, "1.0.0");
        assert_eq!(cfg.boot_mode, BootMode::InstalledDisk);
        assert_eq!(cfg.default_lang, Language::English);

        let serialized = cfg.serialize();
        let reparsed = BootSlotConfig::parse(&serialized).expect("serialized config should reparse");
        assert_eq!(cfg, reparsed);
    }

    #[test]
    fn boot_slot_config_ab_rollback_and_confirm() {
        let mut cfg = BootSlotConfig::default();
        assert_eq!(cfg.active_slot, SLOT_A);
        assert_eq!(cfg.inactive_slot(), SLOT_B);

        // Stage update in Slot B with 2 attempts
        cfg.stage_update(SLOT_B, "1.2.0", 2);
        assert_eq!(cfg.pending_slot, Some(SLOT_B));
        assert_eq!(cfg.boot_attempts, 2);
        assert_eq!(cfg.slot_b_version, "1.2.0");

        // Attempt 1 fails before confirm
        assert_eq!(cfg.select_boot_slot(), (SLOT_B, false));
        assert_eq!(cfg.boot_attempts, 1);

        // Attempt 2 fails before confirm
        assert_eq!(cfg.select_boot_slot(), (SLOT_B, false));
        assert_eq!(cfg.boot_attempts, 0);

        // Attempt 3 triggers watchdog rollback to active Slot A
        assert_eq!(cfg.select_boot_slot(), (SLOT_A, true));
        assert_eq!(cfg.pending_slot, None);
        assert_eq!(cfg.active_slot, SLOT_A);

        // Now stage again and confirm successful boot
        cfg.stage_update(SLOT_B, "1.2.1", 2);
        assert_eq!(cfg.select_boot_slot(), (SLOT_B, false));
        assert!(cfg.confirm_boot(SLOT_B));
        assert_eq!(cfg.active_slot, SLOT_B);
        assert_eq!(cfg.pending_slot, None);
        assert_eq!(cfg.boot_attempts, 0);
        assert!(!cfg.confirm_boot(SLOT_B));
    }

    #[test]
    fn boot_slot_config_rejects_invalid_values() {
        assert!(matches!(
            BootSlotConfig::parse("active_slot=C"),
            Err(BootConfigError::InvalidSlot(_))
        ));
        assert!(matches!(
            BootSlotConfig::parse("boot_attempts=notanumber"),
            Err(BootConfigError::InvalidBootAttempts(_))
        ));
        assert!(matches!(
            BootSlotConfig::parse("boot_mode=mars"),
            Err(BootConfigError::InvalidBootMode(_))
        ));
        assert!(matches!(
            BootSlotConfig::parse("default_lang=fr"),
            Err(BootConfigError::InvalidLanguage(_))
        ));
        assert!(matches!(
            BootSlotConfig::parse("missing_equals_sign"),
            Err(BootConfigError::InvalidLine(1))
        ));
    }

    #[test]
    fn elf64_parse_valid_and_load_segments() {
        let code = [0x90u8, 0x90, 0xC3, 0xCC];
        let data = [0xDEu8, 0xAD, 0xBE, 0xEF];
        let note = [1u8, 2, 3, 4];

        let raw = build_synthetic_elf64(
            KERNEL_VIRT_BASE + 0x1000,
            &[
                (PT_LOAD, PF_R | PF_X, KERNEL_VIRT_BASE, 0x200000, &code, 0x1000),
                (PT_NOTE, PF_R, 0, 0, &note, 4),
                (
                    PT_LOAD,
                    PF_R | PF_W,
                    KERNEL_VIRT_BASE + 0x2000,
                    0x202000,
                    &data,
                    0x3000,
                ),
            ],
        );

        let elf = Elf64File::parse(&raw).expect("valid synthetic ELF64 should parse");
        assert_eq!(elf.entry_point(), KERNEL_VIRT_BASE + 0x1000);
        assert_eq!(elf.program_headers().count(), 3);

        let loads: Vec<_> = elf.load_segments().collect();
        assert_eq!(loads.len(), 2);

        assert_eq!(loads[0].vaddr, KERNEL_VIRT_BASE);
        assert_eq!(loads[0].paddr, 0x200000);
        assert!(loads[0].is_readable());
        assert!(loads[0].is_executable());
        assert!(!loads[0].is_writable());
        assert_eq!(loads[0].data, &code);
        assert_eq!(loads[0].bss_size(), 0x1000 - 4);

        assert_eq!(loads[1].vaddr, KERNEL_VIRT_BASE + 0x2000);
        assert!(loads[1].is_readable());
        assert!(loads[1].is_writable());
        assert!(!loads[1].is_executable());
        assert_eq!(loads[1].data, &data);
        assert_eq!(loads[1].bss_size(), 0x3000 - 4);

        assert_eq!(
            elf.virtual_bounds(),
            Some((KERNEL_VIRT_BASE, KERNEL_VIRT_BASE + 0x5000))
        );
    }

    #[test]
    fn elf64_rejects_corrupt_inputs() {
        assert_eq!(Elf64File::parse(&[0u8; 10]).unwrap_err(), ElfError::TooShort);

        let mut bad_magic = build_synthetic_elf64(0x1000, &[]);
        bad_magic[0] = 0x00;
        assert_eq!(Elf64File::parse(&bad_magic).unwrap_err(), ElfError::InvalidMagic);

        let mut not_64 = build_synthetic_elf64(0x1000, &[]);
        not_64[4] = 1; // ELFCLASS32
        assert_eq!(Elf64File::parse(&not_64).unwrap_err(), ElfError::Not64Bit);

        let mut wrong_arch = build_synthetic_elf64(0x1000, &[]);
        wrong_arch[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
        assert_eq!(
            Elf64File::parse(&wrong_arch).unwrap_err(),
            ElfError::UnsupportedMachine(183)
        );

        let bad_memsz = build_synthetic_elf64(
            0x1000,
            &[(PT_LOAD, PF_R, 0x1000, 0x1000, &[1, 2, 3, 4], 2)],
        );
        assert_eq!(
            Elf64File::parse(&bad_memsz).unwrap_err(),
            ElfError::FileSizeExceedsMemSize
        );
    }

    #[test]
    fn spinlock_basic_and_multithreaded() {
        use std::sync::Arc;
        use std::thread;

        let lock = SpinLock::new(41u64);
        assert!(!lock.is_locked());
        {
            let mut g = lock.lock();
            assert!(lock.is_locked());
            assert!(lock.try_lock().is_none());
            *g += 1;
        }
        assert!(!lock.is_locked());
        assert_eq!(*lock.try_lock().unwrap(), 42);

        let shared = Arc::new(SpinLock::new(0usize));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = Arc::clone(&shared);
            handles.push(thread::spawn(move || {
                for _ in 0..2000 {
                    let mut guard = s.lock();
                    *guard += 1;
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(*shared.lock(), 8 * 2000);
    }
}
