//! Platform drivers: ACPI (RSDP/XSDT/FADT/MADT/MCFG/HPET), PCIe ECAM + Legacy PCI,
//! Intel/AMD/VMware chipset database, CMOS RTC, PS/2 keyboard/mouse, VMware vmmouse,
//! and USB xHCI/EHCI HID controllers.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod acpi;
mod io;
pub mod pci;
pub mod ps2;
pub mod rtc;
pub mod usb;
pub mod vmmouse;

use alloc::string::String;
use alloc::vec::Vec;

pub use astralis_abi::{InputEvent, PciDeviceSummary, SystemTime};
use kernel_arch as _;
use kernel_mm as _;

/// Unified platform driver state discovered during kernel bring-up.
pub struct PlatformState {
    pub hhdm_offset: u64,
    pub acpi: Option<acpi::AcpiTables>,
    pub pci_devices: Vec<pci::PciDevice>,
    pub motherboard_chipset: String,
    pub hypervisor: vmmouse::HypervisorVendor,
    pub ps2: ps2::Ps2Controller,
    pub vmmouse: vmmouse::VmmouseDriver,
    pub usb: usb::UsbSubsystem,
}

impl PlatformState {
    /// Initializes all platform subsystems from `rsdp_phys`, `hhdm_offset`, and active display size.
    ///
    /// # Safety
    /// Must be called once during kernel platform bring-up with a valid HHDM mapping.
    pub unsafe fn init(
        rsdp_phys: u64,
        hhdm_offset: u64,
        screen_width: u32,
        screen_height: u32,
    ) -> Self {
        let acpi_tables = if rsdp_phys != 0 {
            acpi::parse_from_rsdp(rsdp_phys, hhdm_offset).ok()
        } else {
            None
        };

        if let Some(fadt) = acpi_tables.as_ref().and_then(|t| t.fadt.as_ref()) {
            if fadt.century_register != 0 {
                rtc::set_century_register(fadt.century_register);
            }
        }

        let mcfg_ref = acpi_tables.as_ref().and_then(|t| t.mcfg.as_ref());
        let pci_devices = pci::scan_all_devices(mcfg_ref, hhdm_offset);
        let motherboard_chipset = pci::detect_motherboard_chipset(&pci_devices);
        let hypervisor = vmmouse::detect_hypervisor();

        let mut ps2_ctrl = ps2::Ps2Controller::new(screen_width, screen_height);
        let _ = ps2_ctrl.init();

        let mut vmm = vmmouse::VmmouseDriver::new(screen_width, screen_height);
        let _ = vmm.detect_and_enable();

        let usb_sub =
            usb::UsbSubsystem::discover_from_pci(&pci_devices, hhdm_offset, screen_width, screen_height);

        Self {
            hhdm_offset,
            acpi: acpi_tables,
            pci_devices,
            motherboard_chipset,
            hypervisor,
            ps2: ps2_ctrl,
            vmmouse: vmm,
            usb: usb_sub,
        }
    }

    /// Exports discovered PCI devices as [`PciDeviceSummary`] entries for Device Manager & `lspci`.
    pub fn pci_summaries(&self) -> Vec<PciDeviceSummary> {
        pci::export_summaries(&self.pci_devices)
    }

    /// Updates cursor bounds after a display mode switch.
    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.ps2.mouse.set_screen_size(width, height);
        self.vmmouse.set_screen_size(width, height);
        self.usb.mouse.set_screen_size(width, height);
    }

    /// Polls PS/2, VMware `vmmouse`, and USB HID inputs into a unified [`InputEvent`] stream.
    pub fn poll_input(&mut self, out: &mut Vec<InputEvent>) {
        let use_vmmouse = self.vmmouse.is_active();
        if use_vmmouse {
            let _ = self.vmmouse.poll_events(out);
        }
        self.ps2.poll_events(out, use_vmmouse);
        let _ = self.usb.poll_events(out);
    }

    /// Reads the current system wall clock via CMOS RTC.
    pub fn read_system_time(&self) -> SystemTime {
        rtc::read_system_time()
    }

    /// Performs a clean ACPI / platform shutdown.
    ///
    /// # Safety
    /// Powers off the machine immediately.
    pub unsafe fn shutdown(&self) {
        let fadt = self.acpi.as_ref().and_then(|t| t.fadt.as_ref());
        acpi::acpi_shutdown(fadt, self.hhdm_offset);
    }

    /// Performs a clean ACPI / platform reboot.
    ///
    /// # Safety
    /// Resets the machine immediately.
    pub unsafe fn reboot(&self) {
        let fadt = self.acpi.as_ref().and_then(|t| t.fadt.as_ref());
        acpi::acpi_reboot(fadt, self.hhdm_offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use astralis_abi::{KeyCode, Modifiers, MouseButtons};
    use core::cell::RefCell;

    // ========================================================================
    // Test Helpers: Synthetic ACPI RAM & Synthetic PCI Config Space
    // ========================================================================

    struct MockAcpiRam {
        base_phys: u64,
        data: Vec<u8>,
    }

    impl MockAcpiRam {
        fn new(base_phys: u64, size: usize) -> Self {
            Self {
                base_phys,
                data: vec![0u8; size],
            }
        }

        fn write(&mut self, phys: u64, bytes: &[u8]) {
            let off = (phys - self.base_phys) as usize;
            self.data[off..off + bytes.len()].copy_from_slice(bytes);
        }
    }

    impl acpi::AcpiMemoryReader for MockAcpiRam {
        fn read_phys(&self, phys_addr: u64, len: usize) -> Option<&[u8]> {
            let off = phys_addr.checked_sub(self.base_phys)? as usize;
            let end = off.checked_add(len)?;
            if end <= self.data.len() {
                Some(&self.data[off..end])
            } else {
                None
            }
        }
    }

    fn build_sdt(sig: &[u8; 4], revision: u8, payload: &[u8]) -> Vec<u8> {
        let total = acpi::SDT_HEADER_LEN + payload.len();
        let mut buf = vec![0u8; total];
        buf[0..4].copy_from_slice(sig);
        buf[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        buf[8] = revision;
        buf[10..16].copy_from_slice(b"ASTRAL");
        buf[16..24].copy_from_slice(b"TESTTBL ");
        buf[acpi::SDT_HEADER_LEN..].copy_from_slice(payload);
        buf[9] = acpi::compute_checksum_byte(&buf, 9);
        assert!(acpi::verify_checksum(&buf));
        buf
    }

    struct MockPciConfig {
        regs: [u8; 256],
        bar_masks: [u32; 6],
        bar_probing: [bool; 6],
    }

    impl MockPciConfig {
        fn new() -> Self {
            Self {
                regs: [0u8; 256],
                bar_masks: [0u32; 6],
                bar_probing: [false; 6],
            }
        }

        fn set_bar(&mut self, idx: usize, initial: u32, size_mask: u32) {
            let off = 0x10 + idx * 4;
            self.regs[off..off + 4].copy_from_slice(&initial.to_le_bytes());
            self.bar_masks[idx] = size_mask;
        }
    }

    impl pci::PciConfigSpace for MockPciConfig {
        fn cfg_read_u32(&self, offset: u16) -> u32 {
            let off = (offset & 0xFC) as usize;
            if (0x10..=0x24).contains(&off) {
                let idx = (off - 0x10) / 4;
                if self.bar_probing[idx] {
                    return self.bar_masks[idx];
                }
            }
            u32::from_le_bytes([
                self.regs[off],
                self.regs[off + 1],
                self.regs[off + 2],
                self.regs[off + 3],
            ])
        }

        fn cfg_read_u16(&self, offset: u16) -> u16 {
            let off = (offset & 0xFE) as usize;
            u16::from_le_bytes([self.regs[off], self.regs[off + 1]])
        }

        fn cfg_read_u8(&self, offset: u16) -> u8 {
            self.regs[offset as usize]
        }

        fn cfg_write_u32(&mut self, offset: u16, value: u32) {
            let off = (offset & 0xFC) as usize;
            if (0x10..=0x24).contains(&off) {
                let idx = (off - 0x10) / 4;
                if value == 0xFFFF_FFFF {
                    self.bar_probing[idx] = true;
                    return;
                } else {
                    self.bar_probing[idx] = false;
                }
            }
            self.regs[off..off + 4].copy_from_slice(&value.to_le_bytes());
        }

        fn cfg_write_u16(&mut self, offset: u16, value: u16) {
            let off = (offset & 0xFE) as usize;
            self.regs[off..off + 2].copy_from_slice(&value.to_le_bytes());
        }

        fn cfg_write_u8(&mut self, offset: u16, value: u8) {
            self.regs[offset as usize] = value;
        }
    }

    // ========================================================================
    // 1. ACPI Tests (Checksum, RSDP, XSDT/RSDT, MADT, MCFG, FADT/DSDT, HPET)
    // ========================================================================

    #[test]
    fn acpi_checksum_and_rsdp_validation() {
        assert!(!acpi::verify_checksum(&[]));
        let mut rsdp = [0u8; 36];
        rsdp[0..8].copy_from_slice(b"RSD PTR ");
        rsdp[9..15].copy_from_slice(b"ASTRAL");
        rsdp[15] = 2; // ACPI 2.0+
        rsdp[16..20].copy_from_slice(&0x0010_1000u32.to_le_bytes());
        rsdp[20..24].copy_from_slice(&36u32.to_le_bytes());
        rsdp[24..32].copy_from_slice(&0x0010_2000u64.to_le_bytes());
        rsdp[8] = acpi::compute_checksum_byte(&rsdp[0..20], 8);
        rsdp[32] = acpi::compute_checksum_byte(&rsdp, 32);

        let parsed = acpi::parse_rsdp_bytes(&rsdp).expect("valid RSDP v2 should parse");
        assert!(parsed.uses_xsdt());
        assert_eq!(parsed.xsdt_phys, 0x0010_2000);
        assert_eq!(parsed.rsdt_phys, 0x0010_1000);

        // Corrupt extended checksum
        let mut bad_ext = rsdp;
        bad_ext[32] ^= 0xFF;
        assert_eq!(acpi::parse_rsdp_bytes(&bad_ext), Err(acpi::AcpiError::InvalidChecksum));

        // Corrupt signature
        let mut bad_sig = rsdp;
        bad_sig[0] = b'X';
        assert_eq!(acpi::parse_rsdp_bytes(&bad_sig), Err(acpi::AcpiError::InvalidSignature));
    }

    #[test]
    fn acpi_full_xsdt_madt_mcfg_fadt_dsdt_hpet_parse() {
        let base = 0x0010_0000u64;
        let mut ram = MockAcpiRam::new(base, 0x10000);

        // Build MADT: LAPIC 0xFEE00000, legacy PIC, 2x LAPIC CPUs (1 enabled, 1 disabled),
        // 1x x2APIC CPU (online-capable), 1x IOAPIC, 2x ISOs (IRQ0->GSI2, IRQ9->GSI9 level-low),
        // and 1x 64-bit LAPIC address override!
        let mut madt_payload = Vec::new();
        madt_payload.extend_from_slice(&0xFEE0_0000u32.to_le_bytes());
        madt_payload.extend_from_slice(&1u32.to_le_bytes()); // PCAT_COMPAT
        // Type 0: CPU 0 (APIC ID 0, enabled)
        madt_payload.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        // Type 0: CPU 1 (APIC ID 2, disabled & not online-capable)
        madt_payload.extend_from_slice(&[0, 8, 1, 2, 0, 0, 0, 0]);
        // Type 9: x2APIC CPU 2 (x2APIC ID 0x104, online-capable bit 1)
        let mut x2rec = [0u8; 16];
        x2rec[0] = 9;
        x2rec[1] = 16;
        x2rec[4..8].copy_from_slice(&0x104u32.to_le_bytes());
        x2rec[8..12].copy_from_slice(&2u32.to_le_bytes());
        x2rec[12..16].copy_from_slice(&2u32.to_le_bytes());
        madt_payload.extend_from_slice(&x2rec);
        // Type 1: IOAPIC ID 8 at 0xFEC00000, GSI base 0
        let mut ioapic_rec = [0u8; 12];
        ioapic_rec[0] = 1;
        ioapic_rec[1] = 12;
        ioapic_rec[2] = 8;
        ioapic_rec[4..8].copy_from_slice(&0xFEC0_0000u32.to_le_bytes());
        ioapic_rec[8..12].copy_from_slice(&0u32.to_le_bytes());
        madt_payload.extend_from_slice(&ioapic_rec);
        // Type 2: ISO IRQ 0 -> GSI 2 (flags=0 conforms)
        let mut iso0 = [0u8; 10];
        iso0[0] = 2;
        iso0[1] = 10;
        iso0[2] = 0;
        iso0[3] = 0;
        iso0[4..8].copy_from_slice(&2u32.to_le_bytes());
        iso0[8..10].copy_from_slice(&0u16.to_le_bytes());
        madt_payload.extend_from_slice(&iso0);
        // Type 2: ISO IRQ 9 -> GSI 9 (active low = 0b11, level = 0b11 << 2 => 0x0F)
        let mut iso9 = [0u8; 10];
        iso9[0] = 2;
        iso9[1] = 10;
        iso9[2] = 0;
        iso9[3] = 9;
        iso9[4..8].copy_from_slice(&9u32.to_le_bytes());
        iso9[8..10].copy_from_slice(&0x000Fu16.to_le_bytes());
        madt_payload.extend_from_slice(&iso9);
        let madt_tbl = build_sdt(b"APIC", 4, &madt_payload);

        // Build MCFG: ECAM base 0xB000_0000, segment 0, bus 0..=255
        let mut mcfg_payload = vec![0u8; 8 + 16];
        mcfg_payload[8..16].copy_from_slice(&0xB000_0000u64.to_le_bytes());
        mcfg_payload[16..18].copy_from_slice(&0u16.to_le_bytes());
        mcfg_payload[18] = 0;
        mcfg_payload[19] = 255;
        let mcfg_tbl = build_sdt(b"MCFG", 1, &mcfg_payload);

        // Build DSDT with AML Name(_S5_, Package(4){ 0x05, 0x05, 0x00, 0x00 })
        let dsdt_aml = [
            0x08, b'_', b'S', b'5', b'_', // NameOp "_S5_"
            0x12, 0x08, 0x04, // PackageOp, PkgLength=8, NumElements=4
            0x0A, 0x05, // BytePrefix 5 (SLP_TYPa)
            0x0A, 0x05, // BytePrefix 5 (SLP_TYPb)
            0x00, 0x00, // ZeroOp, ZeroOp
        ];
        let dsdt_tbl = build_sdt(b"DSDT", 2, &dsdt_aml);
        let dsdt_phys = base + 0x5000;

        // Build FADT (length 244, ACPI 2.0+)
        let mut fadt_payload = vec![0u8; 244 - acpi::SDT_HEADER_LEN];
        fadt_payload[40 - 36..44 - 36].copy_from_slice(&(dsdt_phys as u32).to_le_bytes());
        fadt_payload[48 - 36..52 - 36].copy_from_slice(&0x00B2u32.to_le_bytes()); // SMI_CMD
        fadt_payload[52 - 36] = 0xA0; // ACPI_ENABLE
        fadt_payload[64 - 36..68 - 36].copy_from_slice(&0x0604u32.to_le_bytes()); // PM1a_CNT_BLK
        fadt_payload[89 - 36] = 2; // PM1_CNT_LEN
        fadt_payload[108 - 36] = 0x32; // Century reg
        fadt_payload[109 - 36..111 - 36].copy_from_slice(&0x0002u16.to_le_bytes()); // 8042 present
        fadt_payload[112 - 36..116 - 36].copy_from_slice(&acpi::FadtInfo::FLAG_RESET_REG_SUP.to_le_bytes());
        // Reset GAS: System IO port 0xCF9, reset_value = 0x06
        fadt_payload[116 - 36] = acpi::GAS_SYSTEM_IO;
        fadt_payload[117 - 36] = 8;
        fadt_payload[120 - 36..128 - 36].copy_from_slice(&0x0CF9u64.to_le_bytes());
        fadt_payload[128 - 36] = 0x06;
        fadt_payload[140 - 36..148 - 36].copy_from_slice(&dsdt_phys.to_le_bytes());
        let fadt_tbl = build_sdt(b"FACP", 4, &fadt_payload);

        // Build HPET: MMIO base 0xFED0_0000, 3 comparators (field=2), 64-bit, legacy capable
        let mut hpet_payload = vec![0u8; 56 - acpi::SDT_HEADER_LEN];
        let block_id: u32 = (0x8086u32 << 16) | (1 << 15) | (1 << 13) | (2 << 8) | 0x01;
        hpet_payload[0..4].copy_from_slice(&block_id.to_le_bytes());
        hpet_payload[4] = acpi::GAS_SYSTEM_MEMORY;
        hpet_payload[8..16].copy_from_slice(&0xFED0_0000u64.to_le_bytes());
        hpet_payload[16] = 0; // HPET #0
        hpet_payload[17..19].copy_from_slice(&128u16.to_le_bytes());
        let hpet_tbl = build_sdt(b"HPET", 1, &hpet_payload);

        // Place tables in synthetic RAM
        let madt_phys = base + 0x2000;
        let mcfg_phys = base + 0x3000;
        let fadt_phys = base + 0x4000;
        let hpet_phys = base + 0x6000;
        let xsdt_phys = base + 0x1000;
        let rsdp_phys = base + 0x0100;

        ram.write(madt_phys, &madt_tbl);
        ram.write(mcfg_phys, &mcfg_tbl);
        ram.write(fadt_phys, &fadt_tbl);
        ram.write(dsdt_phys, &dsdt_tbl);
        ram.write(hpet_phys, &hpet_tbl);

        let mut xsdt_payload = Vec::new();
        for addr in [madt_phys, mcfg_phys, fadt_phys, hpet_phys] {
            xsdt_payload.extend_from_slice(&addr.to_le_bytes());
        }
        let xsdt_tbl = build_sdt(b"XSDT", 1, &xsdt_payload);
        ram.write(xsdt_phys, &xsdt_tbl);

        let mut rsdp = [0u8; 36];
        rsdp[0..8].copy_from_slice(b"RSD PTR ");
        rsdp[9..15].copy_from_slice(b"ASTRAL");
        rsdp[15] = 2;
        rsdp[20..24].copy_from_slice(&36u32.to_le_bytes());
        rsdp[24..32].copy_from_slice(&xsdt_phys.to_le_bytes());
        rsdp[8] = acpi::compute_checksum_byte(&rsdp[0..20], 8);
        rsdp[32] = acpi::compute_checksum_byte(&rsdp, 32);
        ram.write(rsdp_phys, &rsdp);

        let tables = acpi::parse_with_reader(rsdp_phys, &ram).expect("synthetic ACPI tree should parse");
        assert_eq!(tables.table_signatures.len(), 4);

        let madt = tables.madt.expect("MADT present");
        assert_eq!(madt.lapic_base, 0xFEE0_0000);
        assert!(madt.has_legacy_pic);
        assert_eq!(madt.cpus.len(), 3);
        assert_eq!(madt.usable_apic_ids(), vec![0, 0x104]);
        assert_eq!(madt.ioapics.len(), 1);
        assert_eq!(madt.ioapics[0].mmio_base, 0xFEC0_0000);
        assert_eq!(
            madt.resolve_isa_irq(0),
            (2, acpi::IrqPolarity::ActiveHigh, acpi::IrqTriggerMode::Edge)
        );
        assert_eq!(
            madt.resolve_isa_irq(9),
            (9, acpi::IrqPolarity::ActiveLow, acpi::IrqTriggerMode::Level)
        );

        let mcfg = tables.mcfg.expect("MCFG present");
        assert_eq!(mcfg.regions.len(), 1);
        assert_eq!(
            mcfg.config_phys_addr(0, 1, 2, 3, 0x10),
            Some(0xB000_0000 + (1 << 20) + (2 << 15) + (3 << 12) + 0x10)
        );

        let fadt = tables.fadt.expect("FADT present");
        assert_eq!(fadt.pm1a_cnt_blk, 0x0604);
        assert_eq!(fadt.slp_typa, Some(5));
        assert_eq!(fadt.slp_typb, Some(5));
        assert_eq!(fadt.century_register, 0x32);
        assert!(fadt.has_reset_reg());
        assert_eq!(fadt.reset_reg.address, 0x0CF9);
        assert_eq!(fadt.reset_value, 0x06);

        let hpet = tables.hpet.expect("HPET present");
        assert_eq!(hpet.base_address, 0xFED0_0000);
        assert_eq!(hpet.comparator_count, 3);
        assert!(hpet.counter_64bit);
        assert!(hpet.legacy_replacement_capable);
        assert_eq!(hpet.pci_vendor_id, 0x8086);
    }

    #[test]
    fn acpi_v1_rsdt_fallback_works() {
        let base = 0x0020_0000u64;
        let mut ram = MockAcpiRam::new(base, 0x4000);

        let mut hpet_payload = vec![0u8; 56 - acpi::SDT_HEADER_LEN];
        hpet_payload[8..16].copy_from_slice(&0xFED0_0000u64.to_le_bytes());
        let hpet_tbl = build_sdt(b"HPET", 1, &hpet_payload);
        let hpet_phys = base + 0x2000;
        ram.write(hpet_phys, &hpet_tbl);

        let rsdt_tbl = build_sdt(b"RSDT", 1, &(hpet_phys as u32).to_le_bytes());
        let rsdt_phys = base + 0x1000;
        ram.write(rsdt_phys, &rsdt_tbl);

        let mut rsdp = [0u8; 20];
        rsdp[0..8].copy_from_slice(b"RSD PTR ");
        rsdp[15] = 0; // ACPI 1.0
        rsdp[16..20].copy_from_slice(&(rsdt_phys as u32).to_le_bytes());
        rsdp[8] = acpi::compute_checksum_byte(&rsdp, 8);
        ram.write(base, &rsdp);

        let tables = acpi::parse_with_reader(base, &ram).expect("ACPI 1.0 RSDT should parse");
        assert!(!tables.rsdp.uses_xsdt());
        assert_eq!(tables.hpet.unwrap().base_address, 0xFED0_0000);
    }

    // ========================================================================
    // 2. PCI Tests (BAR Decoder, MSI/MSI-X Capabilities, Chipset DB)
    // ========================================================================

    #[test]
    fn pci_bar_32bit_64bit_io_and_msi_msix_capabilities() {
        let mut cfg = MockPciConfig::new();
        // Command = IO | MEM | BUS_MASTER, Status = CAP_LIST
        cfg.regs[0x04..0x06].copy_from_slice(&0x0007u16.to_le_bytes());
        cfg.regs[0x06..0x08].copy_from_slice(&pci::PCI_STATUS_CAP_LIST.to_le_bytes());
        // BAR0: 64-bit prefetchable MMIO at 0x0000_0002_E000_0000, size 16 MiB
        cfg.set_bar(0, 0xE000_000C, 0xFF00_000C);
        cfg.set_bar(1, 0x0000_0002, 0xFFFF_FFFF);
        // BAR2: 32-bit MMIO at 0xFEBD_0000, size 64 KiB
        cfg.set_bar(2, 0xFEBD_0000, 0xFFFF_0000);
        // BAR3: I/O port at 0xC000, size 256 bytes
        cfg.set_bar(3, 0x0000_C001, 0xFFFF_FF01);

        // Capability list: 0x50 = MSI (64-bit, 4 vectors max) -> 0x70 = MSI-X (16 entries, BIR=2, off=0x2000)
        cfg.regs[0x34] = 0x50;
        cfg.regs[0x50] = pci::PCI_CAP_ID_MSI;
        cfg.regs[0x51] = 0x70;
        // MSI control: bit 7 (64-bit) | MMC=2 (4 vectors)
        cfg.regs[0x52..0x54].copy_from_slice(&((1u16 << 7) | (2u16 << 1)).to_le_bytes());

        cfg.regs[0x70] = pci::PCI_CAP_ID_MSIX;
        cfg.regs[0x71] = 0x00;
        cfg.regs[0x72..0x74].copy_from_slice(&15u16.to_le_bytes()); // table_size = 16
        cfg.regs[0x74..0x78].copy_from_slice(&(0x2000u32 | 2).to_le_bytes()); // BIR 2, offset 0x2000
        cfg.regs[0x78..0x7C].copy_from_slice(&(0x3000u32 | 2).to_le_bytes()); // PBA BIR 2, offset 0x3000

        let bar0 = pci::decode_bar_with_ops(&mut cfg, 6, 0).expect("64-bit BAR0");
        assert_eq!(bar0.kind, pci::PciBarKind::Memory);
        assert!(bar0.is_64bit);
        assert!(bar0.prefetchable);
        assert_eq!(bar0.address, 0x0000_0002_E000_0000);
        assert_eq!(bar0.size, 16 * 1024 * 1024);

        let bar2 = pci::decode_bar_with_ops(&mut cfg, 6, 2).expect("32-bit BAR2");
        assert_eq!(bar2.address, 0xFEBD_0000);
        assert_eq!(bar2.size, 64 * 1024);

        let bar3 = pci::decode_bar_with_ops(&mut cfg, 6, 3).expect("IO BAR3");
        assert_eq!(bar3.kind, pci::PciBarKind::Io);
        assert_eq!(bar3.address, 0xC000);
        assert_eq!(bar3.size, 256);

        // Verify Command register was cleanly restored after BAR probes
        assert_eq!(pci::PciConfigSpace::cfg_read_u16(&cfg, 0x04), 0x0007);

        // MSI capability parse + enable
        let msi = pci::parse_msi_with_ops(&cfg).expect("MSI present");
        assert!(msi.is_64bit);
        assert_eq!(msi.max_vectors, 4);
        assert!(!msi.enabled);

        assert!(pci::enable_msi_with_ops(&mut cfg, 0x42, 3));
        let msi_after = pci::parse_msi_with_ops(&cfg).unwrap();
        assert!(msi_after.enabled);
        assert_eq!(pci::PciConfigSpace::cfg_read_u32(&cfg, 0x54), 0xFEE0_3000);
        assert_eq!(pci::PciConfigSpace::cfg_read_u32(&cfg, 0x58), 0);
        assert_eq!(pci::PciConfigSpace::cfg_read_u16(&cfg, 0x5C), 0x0042);
        assert_ne!(
            pci::PciConfigSpace::cfg_read_u16(&cfg, 0x04) & pci::PCI_CMD_INTX_DISABLE,
            0
        );

        // MSI-X capability parse
        let msix = pci::parse_msix_with_ops(&cfg).expect("MSI-X present");
        assert_eq!(msix.table_size, 16);
        assert_eq!(msix.table_bir, 2);
        assert_eq!(msix.table_offset, 0x2000);
        assert_eq!(msix.pba_bir, 2);
        assert_eq!(msix.pba_offset, 0x3000);
    }

    #[test]
    fn pci_chipset_and_hardware_database_coverage() {
        // Intel 6-Series (H61, P67, Z68/Z67)
        assert!(pci::describe_pci_device(0x8086, 0x1C5C, 0x06, 0x01, 0).contains("H61"));
        assert!(pci::describe_pci_device(0x8086, 0x1C46, 0x06, 0x01, 0).contains("P67"));
        assert!(pci::describe_pci_device(0x8086, 0x1C44, 0x06, 0x01, 0).contains("Z68/Z67"));
        // Intel Q35 / ICH9 / 600-800 Series
        assert!(pci::describe_pci_device(0x8086, 0x29C0, 0x06, 0x00, 0).contains("Q35"));
        assert!(pci::describe_pci_device(0x8086, 0x2918, 0x06, 0x01, 0).contains("ICH9"));
        assert!(pci::describe_pci_device(0x8086, 0x7A84, 0x06, 0x01, 0).contains("600-Series"));
        assert!(pci::describe_pci_device(0x8086, 0xAE04, 0x06, 0x01, 0).contains("800-Series"));
        // AMD 990FX / 970 / SB950 / AM4 / AM5
        assert!(pci::describe_pci_device(0x1002, 0x5A14, 0x06, 0x00, 0).contains("990FX"));
        assert!(pci::describe_pci_device(0x1002, 0x439D, 0x06, 0x01, 0).contains("SB950"));
        assert!(pci::describe_pci_device(0x1022, 0x790E, 0x06, 0x01, 0).contains("AM4/AM5"));
        // VMware 0x15AD
        assert!(pci::describe_pci_device(0x15AD, 0x0405, 0x03, 0x00, 0).contains("SVGA II"));
        assert!(pci::describe_pci_device(0x15AD, 0x07B0, 0x02, 0x00, 0).contains("VMXNET3"));
        assert!(pci::describe_pci_device(0x15AD, 0x07C0, 0x01, 0x00, 0).contains("PVSCSI"));
        // NVIDIA, AMD Radeon, Realtek, Intel NIC
        assert!(pci::describe_pci_device(0x10DE, 0x2684, 0x03, 0x00, 0).contains("RTX 40-Series"));
        assert!(pci::describe_pci_device(0x1002, 0x744C, 0x03, 0x00, 0).contains("RX 7000"));
        assert!(pci::describe_pci_device(0x10EC, 0x8168, 0x02, 0x00, 0).contains("RTL8111/8168"));
        assert!(pci::describe_pci_device(0x10EC, 0x8125, 0x02, 0x00, 0).contains("RTL8125"));
        assert!(pci::describe_pci_device(0x8086, 0x100E, 0x02, 0x00, 0).contains("e1000"));
        // Generic NVMe fallback
        let nvme_desc = pci::describe_pci_device(0x144D, 0xA80A, 0x01, 0x08, 0x02);
        assert!(nvme_desc.contains("Samsung") && nvme_desc.contains("NVMe"));
    }

    // ========================================================================
    // 3. RTC Tests (BCD, 12h/24h, Leap Years, UTC <-> KST +9h)
    // ========================================================================

    #[test]
    fn rtc_bcd_24h_12h_and_kst_rollover() {
        assert_eq!(rtc::bcd_to_bin(0x59), 59);
        assert_eq!(rtc::bcd_to_bin(0x26), 26);
        assert_eq!(rtc::bin_to_bcd(47), 0x47);

        // 2026-12-26 18:10:45 UTC (BCD, 24h) -> 2026-12-27 03:10:45 KST (Sunday = 0)
        let raw_utc = rtc::RawRtcSnapshot {
            second: 0x45,
            minute: 0x10,
            hour: 0x18,
            day: 0x26,
            month: 0x12,
            year: 0x26,
            century: 0x20,
            status_b: 0x02, // 24-hour, BCD
        };
        let utc = rtc::decode_raw_rtc(raw_utc, rtc::TZ_UTC);
        assert_eq!(utc.year, 2026);
        assert_eq!(utc.month, 12);
        assert_eq!(utc.day, 26);
        assert_eq!(utc.hour, 18);
        assert_eq!(utc.minute, 10);
        assert_eq!(utc.second, 45);
        assert_eq!(utc.weekday, 6); // Saturday

        let kst = rtc::decode_raw_rtc(raw_utc, rtc::TZ_KST);
        assert_eq!(kst.year, 2026);
        assert_eq!(kst.month, 12);
        assert_eq!(kst.day, 27);
        assert_eq!(kst.hour, 3);
        assert_eq!(kst.minute, 10);
        assert_eq!(kst.weekday, 0); // Sunday
        assert_eq!(kst.tz_offset_minutes, 540);

        // Leap year rollover: 2024-02-28 20:00 UTC -> 2024-02-29 05:00 KST
        let leap_raw = rtc::RawRtcSnapshot {
            second: 0x00,
            minute: 0x00,
            hour: 0x20,
            day: 0x28,
            month: 0x02,
            year: 0x24,
            century: 0x20,
            status_b: 0x02,
        };
        let leap_kst = rtc::decode_raw_rtc(leap_raw, rtc::TZ_KST);
        assert_eq!((leap_kst.year, leap_kst.month, leap_kst.day, leap_kst.hour), (2024, 2, 29, 5));

        // Year boundary rollover: 2026-12-31 20:30 UTC -> 2027-01-01 05:30 KST
        let nye_raw = rtc::RawRtcSnapshot {
            second: 0,
            minute: 30,
            hour: 20,
            day: 31,
            month: 12,
            year: 26,
            century: 20,
            status_b: 0x06, // Binary + 24h
        };
        let ny_kst = rtc::decode_raw_rtc(nye_raw, rtc::TZ_KST);
        assert_eq!((ny_kst.year, ny_kst.month, ny_kst.day, ny_kst.hour, ny_kst.minute), (2027, 1, 1, 5, 30));

        // 12-hour BCD mode: 12:15 AM -> 00:15, 03:45 PM -> 15:45
        let am12 = rtc::RawRtcSnapshot {
            second: 0x00,
            minute: 0x15,
            hour: 0x12, // 12 AM (PM bit clear)
            day: 0x01,
            month: 0x01,
            year: 0x26,
            century: 0x20,
            status_b: 0x00, // 12h + BCD
        };
        assert_eq!(rtc::decode_raw_rtc(am12, rtc::TZ_UTC).hour, 0);

        let pm3 = rtc::RawRtcSnapshot {
            hour: 0x83, // 3 PM (PM bit 0x80 set)
            ..am12
        };
        assert_eq!(rtc::decode_raw_rtc(pm3, rtc::TZ_UTC).hour, 15);
    }

    // ========================================================================
    // 4. PS/2 Keyboard & Mouse Decoder Tests
    // ========================================================================

    #[test]
    fn ps2_keyboard_scancodes_modifiers_extended_and_korean() {
        let mut kbd = ps2::Ps2KeyboardDecoder::new();

        // Lowercase 'a' (0x1E)
        let ev = kbd.feed_scancode(0x1E).unwrap();
        assert_eq!(
            ev,
            InputEvent::KeyDown {
                code: KeyCode::A,
                ch: Some('a'),
                modifiers: Modifiers::default(),
            }
        );

        // Press LeftShift (0x2A), then 'a' -> 'A', then '1' -> '!'
        assert!(matches!(
            kbd.feed_scancode(0x2A),
            Some(InputEvent::KeyDown { code: KeyCode::LeftShift, .. })
        ));
        if let Some(InputEvent::KeyDown { code, ch, modifiers }) = kbd.feed_scancode(0x1E) {
            assert_eq!(code, KeyCode::A);
            assert_eq!(ch, Some('A'));
            assert!(modifiers.shift);
        } else {
            panic!("expected shifted A");
        }
        if let Some(InputEvent::KeyDown { ch, .. }) = kbd.feed_scancode(0x02) {
            assert_eq!(ch, Some('!'));
        } else {
            panic!("expected shifted 1 -> !");
        }
        // Release LeftShift (0xAA)
        assert!(matches!(
            kbd.feed_scancode(0xAA),
            Some(InputEvent::KeyUp { code: KeyCode::LeftShift, .. })
        ));

        // Toggle CapsLock (0x3A): 'a' -> 'A', '1' -> '1' (digits unaffected by CapsLock)
        let _ = kbd.feed_scancode(0x3A);
        let _ = kbd.feed_scancode(0xBA);
        assert!(kbd.modifiers().caps_lock);
        if let Some(InputEvent::KeyDown { ch, .. }) = kbd.feed_scancode(0x1E) {
            assert_eq!(ch, Some('A'));
        }
        if let Some(InputEvent::KeyDown { ch, .. }) = kbd.feed_scancode(0x02) {
            assert_eq!(ch, Some('1'));
        }

        // Extended E0 ArrowUp (0xE0, 0x48) & Delete (0xE0, 0x53)
        assert!(kbd.feed_scancode(0xE0).is_none());
        assert!(matches!(
            kbd.feed_scancode(0x48),
            Some(InputEvent::KeyDown { code: KeyCode::ArrowUp, ch: None, .. })
        ));
        assert!(kbd.feed_scancode(0xE0).is_none());
        assert!(matches!(
            kbd.feed_scancode(0x53),
            Some(InputEvent::KeyDown { code: KeyCode::Delete, ch: None, .. })
        ));

        // RightAlt-Hangul (0xE0, 0x38) -> HangulToggle by default, plus Korean 106-key 0xF2 / 0xF1
        assert!(kbd.feed_scancode(0xE0).is_none());
        assert!(matches!(
            kbd.feed_scancode(0x38),
            Some(InputEvent::KeyDown { code: KeyCode::HangulToggle, .. })
        ));
        assert!(matches!(
            kbd.feed_scancode(0xF2),
            Some(InputEvent::KeyDown { code: KeyCode::HangulToggle, .. })
        ));
        assert!(matches!(
            kbd.feed_scancode(0xF1),
            Some(InputEvent::KeyDown { code: KeyCode::Hanja, .. })
        ));
    }

    #[test]
    fn ps2_mouse_3byte_and_4byte_wheel_packets() {
        let mut mouse = ps2::Ps2MouseDecoder::new(1280, 800, true);
        assert_eq!(mouse.cursor_position(), (640, 400));

        let mut events = Vec::new();
        // Desynchronized byte (bit 3 clear) is safely discarded
        assert!(mouse.feed_byte(0x00, &mut events).is_none());

        // 4-byte IntelliMouse packet: Left button pressed (0x09), dx=+12, dy_ps2=+10 (screen dy=-10), wheel=-1 (0x0F -> scroll up +1)
        assert!(mouse.feed_byte(0x09, &mut events).is_none());
        assert!(mouse.feed_byte(12, &mut events).is_none());
        assert!(mouse.feed_byte(10, &mut events).is_none());
        let pkt = mouse.feed_byte(0x0F, &mut events).expect("4-byte packet complete");

        assert_eq!(pkt.dx, 12);
        assert_eq!(pkt.dy, -10);
        assert_eq!(pkt.wheel, 1);
        assert!(pkt.buttons.left);
        assert_eq!(mouse.cursor_position(), (652, 390));

        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0],
            InputEvent::MouseMove {
                x: 652,
                y: 390,
                dx: 12,
                dy: -10,
                absolute: false,
            }
        );
        assert_eq!(
            events[1],
            InputEvent::MouseButton {
                buttons: MouseButtons {
                    left: true,
                    right: false,
                    middle: false,
                },
                x: 652,
                y: 390,
            }
        );
        assert_eq!(
            events[2],
            InputEvent::MouseScroll {
                delta_y: 1,
                x: 652,
                y: 390,
            }
        );

        // Negative dx (-5 => sign bit 0x10, raw 0xFB) & negative PS/2 dy (-20 => sign bit 0x20, raw 0xEC => screen +20)
        events.clear();
        let _ = mouse.feed_byte(0x08 | 0x10 | 0x20, &mut events);
        let _ = mouse.feed_byte(0xFB, &mut events);
        let _ = mouse.feed_byte(0xEC, &mut events);
        let pkt2 = mouse.feed_byte(0x01, &mut events).unwrap(); // wheel +1 => scroll down (-1)
        assert_eq!(pkt2.dx, -5);
        assert_eq!(pkt2.dy, 20);
        assert_eq!(pkt2.wheel, -1);
        assert_eq!(mouse.cursor_position(), (647, 410));
    }

    // ========================================================================
    // 5. VMware Backdoor & vmmouse Tests
    // ========================================================================

    struct MockVmwareBackdoor {
        compatible: bool,
        magic_ok: bool,
        version_id: u32,
        queue: RefCell<Vec<(u32, u32, u32, u32)>>,
        absolute_requested: RefCell<bool>,
    }

    impl vmmouse::VmwareBackdoorTransport for MockVmwareBackdoor {
        fn is_hypervisor_compatible(&self) -> bool {
            self.compatible
        }

        fn call(&self, command: u32, param: u32) -> vmmouse::BackdoorRegs {
            match command {
                vmmouse::VMMOUSE_CMD_GETVERSION => vmmouse::BackdoorRegs {
                    eax: 6,
                    ebx: if self.magic_ok { vmmouse::VMWARE_MAGIC } else { 0xFFFF_FFFF },
                    ecx: 1,
                    ..Default::default()
                },
                vmmouse::VMMOUSE_CMD_ABSPOINTER_COMMAND => {
                    if param == vmmouse::VMMOUSE_SUBCMD_REQUEST_ABSOLUTE {
                        *self.absolute_requested.borrow_mut() = true;
                    }
                    vmmouse::BackdoorRegs::default()
                }
                vmmouse::VMMOUSE_CMD_ABSPOINTER_STATUS => {
                    let words = if !*self.absolute_requested.borrow() {
                        1
                    } else {
                        (self.queue.borrow().len() as u32) * 4
                    };
                    vmmouse::BackdoorRegs {
                        eax: words,
                        ..Default::default()
                    }
                }
                vmmouse::VMMOUSE_CMD_ABSPOINTER_DATA => {
                    if param == 1 {
                        vmmouse::BackdoorRegs {
                            eax: self.version_id,
                            ..Default::default()
                        }
                    } else if let Some((st, x, y, z)) = self.queue.borrow_mut().pop() {
                        vmmouse::BackdoorRegs {
                            eax: st,
                            ebx: x,
                            ecx: y,
                            edx: z,
                            ..Default::default()
                        }
                    } else {
                        vmmouse::BackdoorRegs::default()
                    }
                }
                _ => vmmouse::BackdoorRegs::default(),
            }
        }
    }

    #[test]
    fn vmmouse_detection_guard_and_absolute_scaling() {
        assert!(!vmmouse::HypervisorVendor::None.may_probe_vmware_backdoor());
        assert!(vmmouse::classify_hypervisor_signature(b"VMwareVMware").may_probe_vmware_backdoor());
        assert!(vmmouse::classify_hypervisor_signature(b"TCGTCGTCGTCG").may_probe_vmware_backdoor());

        // Non-VMware bare metal cleanly refuses to enable without touching backdoor
        let bare_metal = MockVmwareBackdoor {
            compatible: false,
            magic_ok: true,
            version_id: vmmouse::VMMOUSE_VERSION_ID,
            queue: RefCell::new(Vec::new()),
            absolute_requested: RefCell::new(false),
        };
        let mut drv = vmmouse::VmmouseDriver::new(1280, 800);
        assert!(!drv.detect_and_enable_with(&bare_metal));
        assert!(!drv.is_active());

        // Valid VMware hypervisor handshake + absolute pointer poll (bottom-right corner + left click + scroll)
        let vmware = MockVmwareBackdoor {
            compatible: true,
            magic_ok: true,
            version_id: vmmouse::VMMOUSE_VERSION_ID,
            queue: RefCell::new(vec![(
                vmmouse::VMMOUSE_LEFT_BUTTON,
                65535,
                32768,
                0xFF, // -1 => scroll up (+1)
            )]),
            absolute_requested: RefCell::new(false),
        };
        assert!(drv.detect_and_enable_with(&vmware));
        assert!(drv.is_active());
        assert!(*vmware.absolute_requested.borrow());

        let mut events = Vec::new();
        assert_eq!(drv.poll_events_with(&vmware, &mut events), 1);
        assert_eq!(drv.cursor_position(), (1279, 400));
        assert_eq!(
            events[0],
            InputEvent::MouseMove {
                x: 1279,
                y: 400,
                dx: 1279 - 640,
                dy: 0,
                absolute: true,
            }
        );
        assert!(matches!(
            events[1],
            InputEvent::MouseButton {
                buttons: MouseButtons { left: true, right: false, middle: false },
                x: 1279,
                y: 400
            }
        ));
        assert_eq!(
            events[2],
            InputEvent::MouseScroll {
                delta_y: 1,
                x: 1279,
                y: 400,
            }
        );
    }

    // ========================================================================
    // 6. USB xHCI/EHCI Port Speeds & HID Boot Report Decoder Tests
    // ========================================================================

    #[test]
    fn usb_xhci_ehci_port_speed_enumeration() {
        // xHCI SuperSpeed connected, enabled, powered (speed ID = 4 in bits 10..13)
        let xhci_ss = usb::parse_xhci_portsc(1, (1 << 0) | (1 << 1) | (1 << 9) | (4 << 10));
        assert!(xhci_ss.connected && xhci_ss.enabled && xhci_ss.powered);
        assert_eq!(xhci_ss.speed, usb::UsbSpeed::SuperSpeed);
        assert_eq!(xhci_ss.speed.speed_kbps(), 5_000_000);

        // xHCI Low-Speed (speed ID = 2)
        let xhci_ls = usb::parse_xhci_portsc(2, (1 << 0) | (1 << 9) | (2 << 10));
        assert_eq!(xhci_ls.speed, usb::UsbSpeed::LowSpeed);

        // xHCI disconnected
        let xhci_off = usb::parse_xhci_portsc(3, 1 << 9);
        assert!(!xhci_off.connected);
        assert_eq!(xhci_off.speed, usb::UsbSpeed::Disconnected);

        // EHCI High-Speed connected + enabled + powered
        let ehci_hs = usb::parse_ehci_portsc(1, (1 << 0) | (1 << 2) | (1 << 12));
        assert_eq!(ehci_hs.speed, usb::UsbSpeed::HighSpeed);
        assert!(!ehci_hs.owner_companion);

        // EHCI Low-Speed K-state (LineStatus = 0b01 in bits 10..11) routed to companion
        let ehci_ls = usb::parse_ehci_portsc(2, (1 << 0) | (1 << 10) | (1 << 12) | (1 << 13));
        assert_eq!(ehci_ls.speed, usb::UsbSpeed::LowSpeed);
        assert!(ehci_ls.owner_companion);
    }

    #[test]
    fn usb_hid_keyboard_and_mouse_report_decoding() {
        let mut sub = usb::UsbSubsystem::new(1024, 768);
        let mut events = Vec::new();

        // Safe polling with zero controllers / zero reports returns 0 and never faults
        assert_eq!(sub.poll_events(&mut events), 0);

        // HID Keyboard report: LeftShift (0x02) + 'H' (0x0B) + Hangul LANG1 (0x90)
        sub.submit_keyboard_report([usb::HID_MOD_LEFT_SHIFT, 0, 0x0B, 0x90, 0, 0, 0, 0]);
        // Rollover error packet (0x01) must be safely ignored
        sub.submit_keyboard_report([usb::HID_MOD_LEFT_SHIFT, 0, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01]);
        // Release all keys
        sub.submit_keyboard_report([0, 0, 0, 0, 0, 0, 0, 0]);

        // HID Mouse 4-byte wheel report: Right button (0x02), dx=+15, dy=-8, wheel=+2
        sub.submit_mouse_report(&[0x02, 15, (-8i8) as u8, 2]);

        let count = sub.poll_events(&mut events);
        assert!(count >= 6);

        assert!(events.iter().any(|e| matches!(
            e,
            InputEvent::KeyDown { code: KeyCode::H, ch: Some('H'), modifiers } if modifiers.shift
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            InputEvent::KeyDown { code: KeyCode::HangulToggle, .. }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            InputEvent::KeyUp { code: KeyCode::H, .. }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            InputEvent::MouseMove { x: 527, y: 376, dx: 15, dy: -8, absolute: false }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            InputEvent::MouseButton { buttons: MouseButtons { right: true, .. }, .. }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            InputEvent::MouseScroll { delta_y: 2, .. }
        )));
    }

    #[test]
    fn acpi_madt_64bit_override_and_corrupt_table_rejection() {
        // MADT with Type 5 64-bit LAPIC Address Override (0x0000_0001_FEE0_0000)
        let mut payload = Vec::new();
        payload.extend_from_slice(&0xFEE0_0000u32.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        let mut ovr = [0u8; 12];
        ovr[0] = 5;
        ovr[1] = 12;
        ovr[4..12].copy_from_slice(&0x0000_0001_FEE0_0000u64.to_le_bytes());
        payload.extend_from_slice(&ovr);

        let mut madt_tbl = build_sdt(b"APIC", 4, &payload);
        let parsed = acpi::parse_madt_bytes(&madt_tbl).expect("valid MADT with 64-bit override");
        assert_eq!(parsed.lapic_base, 0x0000_0001_FEE0_0000);
        assert!(!parsed.has_legacy_pic);

        // Corrupt a byte -> checksum rejection
        madt_tbl[40] ^= 0x55;
        assert_eq!(acpi::parse_madt_bytes(&madt_tbl), Err(acpi::AcpiError::InvalidChecksum));

        // Corrupt MCFG & HPET checksum rejections
        let mut mcfg_tbl = build_sdt(b"MCFG", 1, &vec![0u8; 24]);
        mcfg_tbl[9] ^= 1;
        assert_eq!(acpi::parse_mcfg_bytes(&mcfg_tbl), Err(acpi::AcpiError::InvalidChecksum));

        let mut hpet_tbl = build_sdt(b"HPET", 1, &vec![0u8; 20]);
        hpet_tbl[9] ^= 1;
        assert_eq!(acpi::parse_hpet_bytes(&hpet_tbl), Err(acpi::AcpiError::InvalidChecksum));
    }

    #[test]
    fn pci_32bit_msi_cycle_guard_and_summaries() {
        let mut cfg = MockPciConfig::new();
        cfg.regs[0x06..0x08].copy_from_slice(&pci::PCI_STATUS_CAP_LIST.to_le_bytes());
        cfg.regs[0x34] = 0x40;
        // Self-looping capability after 32-bit MSI at 0x40 -> 0x60 -> 0x40
        cfg.regs[0x40] = pci::PCI_CAP_ID_MSI;
        cfg.regs[0x41] = 0x60;
        cfg.regs[0x42..0x44].copy_from_slice(&0u16.to_le_bytes()); // 32-bit MSI, 1 vector
        cfg.regs[0x60] = pci::PCI_CAP_ID_PM;
        cfg.regs[0x61] = 0x40; // Cycle back to 0x40!

        let caps = pci::enumerate_capabilities_with_ops(&cfg);
        assert_eq!(caps.len(), 2);
        assert!(pci::enable_msi_with_ops(&mut cfg, 0x35, 1));
        assert_eq!(pci::PciConfigSpace::cfg_read_u32(&cfg, 0x44), 0xFEE0_1000);
        assert_eq!(pci::PciConfigSpace::cfg_read_u16(&cfg, 0x48), 0x0035);

        let lpc_dev = pci::PciDevice {
            segment: 0,
            bus: 0,
            device: 31,
            function: 0,
            vendor_id: 0x8086,
            device_id: 0x1C46,
            class_code: 0x06,
            subclass: 0x01,
            prog_if: 0,
            revision: 5,
            header_type: 0,
            subsystem_vendor_id: 0x1043,
            subsystem_id: 0x844D,
            irq_line: 0,
            irq_pin: 0,
            access: pci::PciAccessMode::LegacyIo,
            hhdm_offset: 0,
        };
        let list = vec![lpc_dev];
        assert!(pci::detect_motherboard_chipset(&list).contains("P67"));
        let summaries = pci::export_summaries(&list);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].vendor_id, 0x8086);
        assert_eq!(summaries[0].device_id, 0x1C46);
        assert!(summaries[0].description.contains("P67"));
    }

    #[test]
    fn rtc_negative_tz_and_non_leap_year_rollover() {
        // 2025-02-28 20:00 UTC -> 2025-03-01 05:00 KST (2025 is not a leap year)
        let non_leap = rtc::RawRtcSnapshot {
            second: 0,
            minute: 0,
            hour: 20,
            day: 28,
            month: 2,
            year: 25,
            century: 20,
            status_b: 0x06,
        };
        let kst = rtc::decode_raw_rtc(non_leap, rtc::TZ_KST);
        assert_eq!((kst.year, kst.month, kst.day, kst.hour), (2025, 3, 1, 5));

        // 2026-01-01 02:30 UTC shifted to PST (-480 min) -> 2025-12-31 18:30
        let jan1 = rtc::RawRtcSnapshot {
            second: 0,
            minute: 30,
            hour: 2,
            day: 1,
            month: 1,
            year: 26,
            century: 20,
            status_b: 0x06,
        };
        let pst = rtc::decode_raw_rtc(jan1, -480);
        assert_eq!((pst.year, pst.month, pst.day, pst.hour, pst.minute), (2025, 12, 31, 18, 30));
    }

    #[test]
    fn ps2_pause_dual_shift_and_3byte_mouse() {
        let mut kbd = ps2::Ps2KeyboardDecoder::new();
        // Hold LeftShift + RightShift, release LeftShift -> shift must remain true
        let _ = kbd.feed_scancode(0x2A);
        let _ = kbd.feed_scancode(0x36);
        let _ = kbd.feed_scancode(0xAA);
        assert!(kbd.modifiers().shift);
        let _ = kbd.feed_scancode(0xB6);
        assert!(!kbd.modifiers().shift);

        // Toggle RightAlt mode off -> 0xE0 0x38 produces KeyCode::RightAlt and sets alt modifier
        kbd.set_right_alt_as_hangul(false);
        assert!(kbd.feed_scancode(0xE0).is_none());
        assert!(matches!(
            kbd.feed_scancode(0x38),
            Some(InputEvent::KeyDown { code: KeyCode::RightAlt, modifiers, .. }) if modifiers.alt
        ));

        // 6-byte Pause sequence
        for b in [0xE1, 0x1D, 0x45, 0xE1, 0x9D] {
            assert!(kbd.feed_scancode(b).is_none());
        }
        assert!(matches!(
            kbd.feed_scancode(0xC5),
            Some(InputEvent::KeyDown { code: KeyCode::Pause, .. })
        ));

        // 3-byte PS/2 mouse mode + overflow discard + screen edge clamping
        let mut mouse = ps2::Ps2MouseDecoder::new(800, 600, false);
        let mut evs = Vec::new();
        // Overflow packet (bit 6 = 0x40) discarded
        let _ = mouse.feed_byte(0x48, &mut evs);
        let _ = mouse.feed_byte(0x10, &mut evs);
        assert!(mouse.feed_byte(0x10, &mut evs).is_none());
        assert!(evs.is_empty());

        // Valid 3-byte packet moving right +20, down 0
        let _ = mouse.feed_byte(0x08, &mut evs);
        let _ = mouse.feed_byte(20, &mut evs);
        let pkt = mouse.feed_byte(0, &mut evs).expect("3-byte packet");
        assert_eq!((pkt.dx, pkt.dy, pkt.wheel), (20, 0, 0));
    }

    #[test]
    fn usb_poll_hook_and_mouse_clamping() {
        fn mock_hook(sub: &mut usb::UsbSubsystem) {
            sub.submit_mouse_report(&[0x01, 127, 127]);
        }

        let mut sub = usb::UsbSubsystem::new(100, 100);
        sub.set_poll_hook(Some(mock_hook));
        let mut events = Vec::new();
        assert_eq!(sub.poll_events(&mut events), 2);
        assert_eq!(sub.mouse.cursor_position(), (99, 99));
    }
}
