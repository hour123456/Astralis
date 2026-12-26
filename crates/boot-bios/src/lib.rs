//! Astralis OS Legacy BIOS Bootloader library module.
//!
//! Exports the exact binary patch headers ([`header::BiosBootHeader`],
//! [`header::MbrPatchHeader`]), offset constants, ACPI/SMBIOS scanners, E820
//! memory map builder, and 4-level paging utilities shared across `bios_stage`,
//! `mbr`, and host unit tests.

#![cfg_attr(not(test), no_std)]

pub mod firmware;
pub mod header;
pub mod memory;
pub mod paging;
pub mod serial;

pub use header::{
    BiosBootHeader, MbrPatchHeader, Stage1Handoff, VbeModeInfo, BIOS_BOOT_HEADER_MAGIC,
    BIOS_BOOT_HEADER_OFFSET, BIOS_BOOT_HEADER_SIZE, BIOS_BOOT_HEADER_VERSION,
    DEFAULT_STAGE2_LBA, DEFAULT_STAGE2_SECTORS, MBR_OFF_STAGE2_LBA, MBR_OFF_STAGE2_SECTORS,
    MBR_PARTITION_TABLE_OFFSET, MBR_PATCH_MAGIC, MBR_PATCH_OFFSET, MBR_SIGNATURE_OFFSET,
    OFF_ACTIVE_SLOT, OFF_BOOT_ATTEMPTS, OFF_BOOT_MODE, OFF_MAGIC, OFF_PENDING_SLOT,
    OFF_SECTOR_SIZE, OFF_SLOT_A_INITRD_BYTES, OFF_SLOT_A_INITRD_LBA, OFF_SLOT_A_KERNEL_BYTES,
    OFF_SLOT_A_KERNEL_LBA, OFF_SLOT_B_INITRD_BYTES, OFF_SLOT_B_INITRD_LBA,
    OFF_SLOT_B_KERNEL_BYTES, OFF_SLOT_B_KERNEL_LBA, OFF_VERSION, PENDING_SLOT_NONE,
    SECTOR_SIZE_HDD, SECTOR_SIZE_ISO,
};

#[cfg(test)]
mod tests {
    use super::*;
    use astralis_abi::{BootMode, MemoryKind, PixelFormat, DEFAULT_HHDM_OFFSET, SLOT_A, SLOT_B};
    use core::mem::offset_of;
    use firmware::{find_acpi_rsdp_in_slice, find_smbios_eps_in_slice};
    use memory::{MemoryMapBuilder, PhysBumpAllocator, RawE820Entry};

    #[test]
    fn bios_boot_header_exact_offsets_and_size() {
        assert_eq!(core::mem::size_of::<BiosBootHeader>(), 60);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, magic), OFF_MAGIC);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, version), OFF_VERSION);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, sector_size), OFF_SECTOR_SIZE);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, boot_mode), OFF_BOOT_MODE);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, active_slot), OFF_ACTIVE_SLOT);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, pending_slot), OFF_PENDING_SLOT);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, boot_attempts), OFF_BOOT_ATTEMPTS);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_a_kernel_lba), OFF_SLOT_A_KERNEL_LBA);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_a_kernel_bytes), OFF_SLOT_A_KERNEL_BYTES);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_a_initrd_lba), OFF_SLOT_A_INITRD_LBA);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_a_initrd_bytes), OFF_SLOT_A_INITRD_BYTES);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_b_kernel_lba), OFF_SLOT_B_KERNEL_LBA);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_b_kernel_bytes), OFF_SLOT_B_KERNEL_BYTES);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_b_initrd_lba), OFF_SLOT_B_INITRD_LBA);
        assert_eq!(BIOS_BOOT_HEADER_OFFSET + offset_of!(BiosBootHeader, slot_b_initrd_bytes), OFF_SLOT_B_INITRD_BYTES);

        let hdr = BiosBootHeader::default_iso();
        assert!(hdr.is_valid());
        assert_eq!(hdr.decoded_boot_mode(), BootMode::LiveInstaller);
    }

    #[test]
    fn mbr_patch_header_exact_offsets_and_size() {
        assert_eq!(core::mem::size_of::<MbrPatchHeader>(), 16);
        assert_eq!(MBR_PATCH_OFFSET + offset_of!(MbrPatchHeader, stage2_lba), MBR_OFF_STAGE2_LBA);
        assert_eq!(
            MBR_PATCH_OFFSET + offset_of!(MbrPatchHeader, stage2_sectors),
            MBR_OFF_STAGE2_SECTORS
        );
        let mbr = MbrPatchHeader::default_gpt();
        let lba = mbr.stage2_lba;
        let sectors = mbr.stage2_sectors;
        assert_eq!(mbr.magic, *b"AMBR");
        assert_eq!(lba, 34);
        assert_eq!(sectors, 64);
    }

    #[test]
    fn ab_slot_selection_and_watchdog_rollback() {
        let mut hdr = BiosBootHeader::default_iso();
        hdr.slot_a_kernel_bytes = 0x10_0000;
        hdr.slot_b_kernel_bytes = 0x12_0000;
        hdr.active_slot = SLOT_A;
        hdr.pending_slot = PENDING_SLOT_NONE;
        assert_eq!(hdr.select_slot(), (SLOT_A, false));

        // Pending update in Slot B with remaining attempts boots Slot B without fallback.
        hdr.pending_slot = SLOT_B;
        hdr.boot_attempts = 2;
        assert_eq!(hdr.select_slot(), (SLOT_B, false));

        // Watchdog exhausted -> rolls back to active Slot A with fallback_triggered = true.
        hdr.boot_attempts = 0;
        assert_eq!(hdr.select_slot(), (SLOT_A, true));

        // Missing kernel in pending Slot B falls back safely to populated Slot A.
        hdr.slot_b_kernel_bytes = 0;
        hdr.boot_attempts = 1;
        assert_eq!(hdr.select_slot(), (SLOT_A, true));
    }

    #[test]
    fn acpi_rsdp_v1_and_v2_checksum_validation() {
        let mut buf = [0u8; 256];
        // Corrupt RSDP at offset 0x20 (bad checksum).
        buf[0x20..0x28].copy_from_slice(b"RSD PTR ");
        buf[0x28] = 0x55; // non-zero sum
        assert_eq!(find_acpi_rsdp_in_slice(&buf, 0xE0000), None);

        // Valid ACPI 2.0 RSDP at offset 0x60.
        buf[0x60..0x68].copy_from_slice(b"RSD PTR ");
        buf[0x60 + 15] = 2; // revision 2
        buf[0x60 + 20..0x60 + 24].copy_from_slice(&36u32.to_le_bytes());
        // Fix v1 checksum byte at +8.
        let sum20: u8 = buf[0x60..0x60 + 20]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[0x60 + 8] = 0u8.wrapping_sub(sum20);
        // Fix v2 extended checksum byte at +32.
        let sum36: u8 = buf[0x60..0x60 + 36]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[0x60 + 32] = 0u8.wrapping_sub(sum36);

        assert_eq!(find_acpi_rsdp_in_slice(&buf, 0xE0000), Some(0xE0060));
    }

    #[test]
    fn smbios_v2_and_v3_checksum_validation() {
        let mut buf = [0u8; 256];
        // Place valid SMBIOS 2.1 at offset 0x20.
        buf[0x20..0x24].copy_from_slice(b"_SM_");
        buf[0x20 + 5] = 0x1F;
        buf[0x20 + 0x10..0x20 + 0x15].copy_from_slice(b"_DMI_");
        let dmi_sum: u8 = buf[0x20 + 0x10..0x20 + 0x1F]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[0x20 + 0x15] = 0u8.wrapping_sub(dmi_sum);
        let sm_sum: u8 = buf[0x20..0x20 + 0x1F]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[0x20 + 4] = 0u8.wrapping_sub(sm_sum);

        assert_eq!(find_smbios_eps_in_slice(&buf, 0xF0000), Some(0xF0020));

        // Add valid SMBIOS 3.0 at offset 0x80; scanner must prefer SMBIOS 3.0.
        buf[0x80..0x85].copy_from_slice(b"_SM3_");
        buf[0x80 + 6] = 24;
        let sm3_sum: u8 = buf[0x80..0x80 + 24]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[0x80 + 5] = 0u8.wrapping_sub(sm3_sum);

        assert_eq!(find_smbios_eps_in_slice(&buf, 0xF0000), Some(0xF0080));
    }

    #[test]
    fn e820_normalization_carving_and_bump_allocator() {
        let raw = [
            RawE820Entry {
                base: 0x0,
                length: 0x9_FC00,
                entry_type: 1,
                acpi_attrs: 1,
            },
            RawE820Entry {
                base: 0x10_0000,
                length: 0x1FF0_0000, // 511 MiB
                entry_type: 1,
                acpi_attrs: 1,
            },
            RawE820Entry {
                base: 0x2000_0000,
                length: 0x10_0000,
                entry_type: 3, // ACPI reclaimable
                acpi_attrs: 1,
            },
            RawE820Entry {
                base: 0x3000_0000,
                length: 0x1000,
                entry_type: 1,
                acpi_attrs: 0, // ignored by ACPI 3.0 bit 0
            },
        ];

        let mut map = MemoryMapBuilder::new();
        map.load_e820(&raw);
        assert_eq!(map.as_slice().len(), 3);
        assert_eq!(map.max_phys_end, 0x2010_0000);

        // Carve low 1 MiB, bootloader reclaimable, and kernel/initrd ranges cleanly with zero overlap.
        map.reserve_range(0, 0x10_0000, MemoryKind::Reserved);
        map.reserve_range(0x0100_0000, 0x0102_0000, MemoryKind::KernelAndModules);
        map.reserve_range(0x0200_0000, 0x0201_0000, MemoryKind::BootloaderReclaimable);
        map.reserve_range(0x0201_0000, 0x0240_0000, MemoryKind::KernelAndModules);
        map.reserve_range(0x0240_0000, 0x0243_0000, MemoryKind::BootloaderReclaimable);
        assert!(map
            .as_slice()
            .iter()
            .any(|r| r.base == 0x0201_0000 && r.kind == MemoryKind::KernelAndModules));
        assert!(map
            .as_slice()
            .iter()
            .any(|r| r.base == 0x0243_0000 && r.kind == MemoryKind::Usable));
        for pair in map.as_slice().windows(2) {
            assert!(
                pair[0].end() <= pair[1].base,
                "overlapping regions: {:?} and {:?}",
                pair[0],
                pair[1]
            );
        }

        let (start, limit) = map.find_usable_region(0x0200_0000, 0x10_0000).unwrap();
        assert_eq!(start, 0x0243_0000);
        let mut alloc = PhysBumpAllocator::new(start, limit);
        assert_eq!(alloc.alloc_raw(0x2000, 0x1000), Some(0x0243_0000));
        assert_eq!(alloc.alloc_raw(0x1000, 0x1000), Some(0x0243_2000));
        assert_eq!(alloc.range_end(), 0x0243_3000);
    }

    #[test]
    fn vbe_mode_info_conversion() {
        let mut vbe: VbeModeInfo = unsafe { core::mem::zeroed() };
        vbe.width = 1280;
        vbe.height = 800;
        vbe.bpp = 32;
        vbe.pitch = 1280 * 4;
        vbe.red_field_pos = 16;
        vbe.blue_field_pos = 0;
        vbe.framebuffer = 0xFD00_0000;

        let fb = vbe.to_framebuffer_info(DEFAULT_HHDM_OFFSET);
        assert!(fb.is_valid());
        assert_eq!(fb.phys_addr, 0xFD00_0000);
        assert_eq!(fb.virt_addr, DEFAULT_HHDM_OFFSET + 0xFD00_0000);
        assert_eq!(fb.width, 1280);
        assert_eq!(fb.height, 800);
        assert_eq!(fb.stride, 1280);
        assert_eq!(fb.bpp, 32);
        assert_eq!(fb.size, 1280 * 800 * 4);
        assert_eq!(fb.format, PixelFormat::Bgr8888);
    }
}
