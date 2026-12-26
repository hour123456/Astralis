//! Native ACPI 1.0 / 2.0+ table parser and power-management controller.
//!
//! Parses RSDP, RSDT/XSDT, MADT (`APIC`), MCFG, FADT (`FACP`), DSDT `_S5_` sleep state,
//! and HPET tables with full checksum validation, plus clean ACPI/hardware shutdown and reboot.

use alloc::vec::Vec;
use core::fmt;

use crate::io;

/// ACPI RSDP 8-byte ASCII signature (`"RSD PTR "`).
pub const RSDP_SIGNATURE: [u8; 8] = *b"RSD PTR ";

/// Standard ACPI System Description Table header length in bytes.
pub const SDT_HEADER_LEN: usize = 36;

/// Generic Address Structure (GAS) address space IDs.
pub const GAS_SYSTEM_MEMORY: u8 = 0x00;
pub const GAS_SYSTEM_IO: u8 = 0x01;
pub const GAS_PCI_CONFIG: u8 = 0x02;

/// ACPI parsing errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpiError {
    NullRsdp,
    InvalidSignature,
    InvalidChecksum,
    TruncatedTable,
    MissingRootSdt,
    MemoryReadFailed,
}

impl fmt::Display for AcpiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NullRsdp => write!(f, "ACPI RSDP physical address is null"),
            Self::InvalidSignature => write!(f, "invalid ACPI table signature"),
            Self::InvalidChecksum => write!(f, "ACPI table checksum mismatch"),
            Self::TruncatedTable => write!(f, "ACPI table shorter than required header"),
            Self::MissingRootSdt => write!(f, "neither XSDT nor RSDT address present in RSDP"),
            Self::MemoryReadFailed => write!(f, "failed to read ACPI table from memory"),
        }
    }
}

/// Verifies an ACPI byte checksum (sum of all bytes modulo 256 must equal 0).
pub fn verify_checksum(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)) == 0
}

/// Computes the checksum byte value required so that `bytes` (excluding checksum index) sums to 0.
pub fn compute_checksum_byte(bytes: &[u8], checksum_index: usize) -> u8 {
    let mut sum = 0u8;
    for (i, &b) in bytes.iter().enumerate() {
        if i != checksum_index {
            sum = sum.wrapping_add(b);
        }
    }
    0u8.wrapping_sub(sum)
}

/// ACPI Generic Address Structure (12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GenericAddress {
    pub address_space: u8,
    pub bit_width: u8,
    pub bit_offset: u8,
    pub access_size: u8,
    pub address: u64,
}

impl GenericAddress {
    /// Parses a 12-byte GAS from `bytes`.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 12 {
            return None;
        }
        Some(Self {
            address_space: bytes[0],
            bit_width: bytes[1],
            bit_offset: bytes[2],
            access_size: bytes[3],
            address: read_u64_le(bytes, 4),
        })
    }

    pub const fn is_present(&self) -> bool {
        self.address != 0
    }
}

/// Parsed ACPI RSDP (Root System Description Pointer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RsdpInfo {
    pub oem_id: [u8; 6],
    pub revision: u8,
    pub rsdt_phys: u32,
    pub xsdt_phys: u64,
}

impl RsdpInfo {
    /// Returns `true` if ACPI 2.0+ XSDT is valid and preferred.
    pub const fn uses_xsdt(&self) -> bool {
        self.revision >= 2 && self.xsdt_phys != 0
    }
}

/// Parsed common ACPI SDT header (36 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdtHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub oem_table_id: [u8; 8],
    pub oem_revision: u32,
    pub creator_id: u32,
    pub creator_revision: u32,
}

impl SdtHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, AcpiError> {
        if bytes.len() < SDT_HEADER_LEN {
            return Err(AcpiError::TruncatedTable);
        }
        let mut signature = [0u8; 4];
        signature.copy_from_slice(&bytes[0..4]);
        let mut oem_id = [0u8; 6];
        oem_id.copy_from_slice(&bytes[10..16]);
        let mut oem_table_id = [0u8; 8];
        oem_table_id.copy_from_slice(&bytes[16..24]);

        let length = read_u32_le(bytes, 4);
        if (length as usize) < SDT_HEADER_LEN {
            return Err(AcpiError::TruncatedTable);
        }

        Ok(Self {
            signature,
            length,
            revision: bytes[8],
            checksum: bytes[9],
            oem_id,
            oem_table_id,
            oem_revision: read_u32_le(bytes, 24),
            creator_id: read_u32_le(bytes, 28),
            creator_revision: read_u32_le(bytes, 32),
        })
    }
}

/// CPU Local APIC / x2APIC entry extracted from MADT for SMP bring-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MadtCpu {
    pub acpi_processor_uid: u32,
    pub apic_id: u32,
    pub is_x2apic: bool,
    pub enabled: bool,
    pub online_capable: bool,
}

impl MadtCpu {
    /// Returns `true` if the CPU is enabled or online-capable per ACPI 6.3+ MADT rules.
    pub const fn is_usable(&self) -> bool {
        self.enabled || self.online_capable
    }
}

/// I/O APIC descriptor extracted from MADT (Type 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoApicEntry {
    pub id: u8,
    pub mmio_base: u32,
    pub gsi_base: u32,
}

/// Interrupt polarity decoded from MADT ISO / NMI MPS INTI flags (bits 0..1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqPolarity {
    ConformsToBus,
    ActiveHigh,
    ActiveLow,
}

/// Interrupt trigger mode decoded from MADT ISO / NMI MPS INTI flags (bits 2..3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqTriggerMode {
    ConformsToBus,
    Edge,
    Level,
}

/// Interrupt Source Override (MADT Type 2) mapping legacy ISA IRQs to GSIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptSourceOverride {
    pub bus_source: u8,
    pub irq_source: u8,
    pub gsi: u32,
    pub flags: u16,
}

impl InterruptSourceOverride {
    pub const fn polarity(&self) -> IrqPolarity {
        match self.flags & 0x03 {
            0x01 => IrqPolarity::ActiveHigh,
            0x03 => IrqPolarity::ActiveLow,
            _ => IrqPolarity::ConformsToBus,
        }
    }

    pub const fn trigger_mode(&self) -> IrqTriggerMode {
        match (self.flags >> 2) & 0x03 {
            0x01 => IrqTriggerMode::Edge,
            0x03 => IrqTriggerMode::Level,
            _ => IrqTriggerMode::ConformsToBus,
        }
    }
}

/// Local APIC NMI routing entry (MADT Type 4 / Type 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalApicNmi {
    pub acpi_processor_uid: u32,
    pub flags: u16,
    pub lint: u8,
    pub is_x2apic: bool,
}

/// Parsed MADT (`APIC`) table describing LAPIC, SMP CPUs, I/O APICs, and ISOs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MadtInfo {
    pub lapic_base: u64,
    pub has_legacy_pic: bool,
    pub cpus: Vec<MadtCpu>,
    pub ioapics: Vec<IoApicEntry>,
    pub isos: Vec<InterruptSourceOverride>,
    pub lapic_nmis: Vec<LocalApicNmi>,
}

impl MadtInfo {
    /// Returns the APIC IDs of all usable CPUs (enabled or online-capable).
    pub fn usable_apic_ids(&self) -> Vec<u32> {
        self.cpus
            .iter()
            .filter(|c| c.is_usable())
            .map(|c| c.apic_id)
            .collect()
    }

    /// Resolves an ISA IRQ (`0..=15`) to `(gsi, polarity, trigger_mode)` applying MADT ISOs.
    pub fn resolve_isa_irq(&self, irq: u8) -> (u32, IrqPolarity, IrqTriggerMode) {
        for iso in &self.isos {
            if iso.bus_source == 0 && iso.irq_source == irq {
                let pol = match iso.polarity() {
                    IrqPolarity::ConformsToBus => IrqPolarity::ActiveHigh,
                    other => other,
                };
                let trig = match iso.trigger_mode() {
                    IrqTriggerMode::ConformsToBus => IrqTriggerMode::Edge,
                    other => other,
                };
                return (iso.gsi, pol, trig);
            }
        }
        (irq as u32, IrqPolarity::ActiveHigh, IrqTriggerMode::Edge)
    }
}

/// Single PCIe ECAM (MMCFG) allocation region from ACPI MCFG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McfgRegion {
    pub base_address: u64,
    pub segment_group: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

impl McfgRegion {
    /// Computes the physical address of a PCIe configuration register inside this ECAM region.
    pub const fn config_phys_addr(&self, bus: u8, device: u8, function: u8, offset: u16) -> Option<u64> {
        if bus < self.start_bus || bus > self.end_bus || device >= 32 || function >= 8 || offset >= 4096 {
            return None;
        }
        let bus_off = ((bus - self.start_bus) as u64) << 20;
        let dev_off = (device as u64) << 15;
        let func_off = (function as u64) << 12;
        Some(self.base_address + bus_off + dev_off + func_off + (offset as u64))
    }
}

/// Parsed MCFG table containing all PCIe ECAM base regions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McfgInfo {
    pub regions: Vec<McfgRegion>,
}

impl McfgInfo {
    /// Finds the physical ECAM address for `(segment, bus, device, function, offset)`.
    pub fn config_phys_addr(
        &self,
        segment: u16,
        bus: u8,
        device: u8,
        function: u8,
        offset: u16,
    ) -> Option<u64> {
        for r in &self.regions {
            if r.segment_group == segment {
                if let Some(addr) = r.config_phys_addr(bus, device, function, offset) {
                    return Some(addr);
                }
            }
        }
        None
    }

    /// Returns the ECAM base address and start bus covering `(segment, bus)`, if any.
    pub fn region_for_bus(&self, segment: u16, bus: u8) -> Option<McfgRegion> {
        self.regions
            .iter()
            .copied()
            .find(|r| r.segment_group == segment && bus >= r.start_bus && bus <= r.end_bus)
    }
}

/// Parsed FADT (`FACP`) power-management, DSDT, and reset metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FadtInfo {
    pub firmware_ctrl: u32,
    pub dsdt_phys: u64,
    pub preferred_pm_profile: u8,
    pub sci_interrupt: u16,
    pub smi_command_port: u32,
    pub acpi_enable: u8,
    pub acpi_disable: u8,
    pub pm1a_cnt_blk: u32,
    pub pm1b_cnt_blk: u32,
    pub x_pm1a_cnt_blk: GenericAddress,
    pub x_pm1b_cnt_blk: GenericAddress,
    pub pm_tmr_blk: u32,
    pub pm1_cnt_len: u8,
    pub century_register: u8,
    pub iapc_boot_arch: u16,
    pub flags: u32,
    pub reset_reg: GenericAddress,
    pub reset_value: u8,
    /// S5 sleep type A extracted from DSDT `_S5_` AML package (if present).
    pub slp_typa: Option<u16>,
    /// S5 sleep type B extracted from DSDT `_S5_` AML package (if present).
    pub slp_typb: Option<u16>,
}

impl FadtInfo {
    /// FADT `flags` bit 10: Reset Register supported.
    pub const FLAG_RESET_REG_SUP: u32 = 1 << 10;
    /// FADT `iapc_boot_arch` bit 1: 8042 PS/2 controller present.
    pub const BOOT_ARCH_8042: u16 = 1 << 1;

    /// Returns `true` if ACPI FADT advertises a valid reset register.
    pub const fn has_reset_reg(&self) -> bool {
        (self.flags & Self::FLAG_RESET_REG_SUP) != 0 && self.reset_reg.is_present()
    }

    /// Returns `true` if the firmware reports a legacy 8042 PS/2 controller (or ACPI 1.0 where field is 0).
    pub const fn has_8042_ps2(&self) -> bool {
        self.iapc_boot_arch == 0 || (self.iapc_boot_arch & Self::BOOT_ARCH_8042) != 0
    }

    /// Resolves effective PM1a control block (I/O port or MMIO GAS).
    pub const fn effective_pm1a_cnt(&self) -> GenericAddress {
        if self.x_pm1a_cnt_blk.is_present() {
            self.x_pm1a_cnt_blk
        } else {
            GenericAddress {
                address_space: GAS_SYSTEM_IO,
                bit_width: self.pm1_cnt_len.saturating_mul(8),
                bit_offset: 0,
                access_size: 2,
                address: self.pm1a_cnt_blk as u64,
            }
        }
    }

    /// Resolves effective PM1b control block (I/O port or MMIO GAS).
    pub const fn effective_pm1b_cnt(&self) -> GenericAddress {
        if self.x_pm1b_cnt_blk.is_present() {
            self.x_pm1b_cnt_blk
        } else {
            GenericAddress {
                address_space: GAS_SYSTEM_IO,
                bit_width: self.pm1_cnt_len.saturating_mul(8),
                bit_offset: 0,
                access_size: 2,
                address: self.pm1b_cnt_blk as u64,
            }
        }
    }
}

/// Parsed HPET (`HPET`) High Precision Event Timer table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HpetInfo {
    pub hardware_rev_id: u8,
    pub comparator_count: u8,
    pub counter_64bit: bool,
    pub legacy_replacement_capable: bool,
    pub pci_vendor_id: u16,
    pub base_address: u64,
    pub address_space: u8,
    pub hpet_number: u8,
    pub minimum_tick: u16,
    pub page_protection: u8,
}

/// Unified collection of parsed ACPI platform tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpiTables {
    pub rsdp: RsdpInfo,
    pub madt: Option<MadtInfo>,
    pub mcfg: Option<McfgInfo>,
    pub fadt: Option<FadtInfo>,
    pub hpet: Option<HpetInfo>,
    pub table_signatures: Vec<[u8; 4]>,
}

/// Parses and validates an ACPI RSDP byte buffer (20 bytes for ACPI 1.0, >= 36 bytes for ACPI 2.0+).
pub fn parse_rsdp_bytes(bytes: &[u8]) -> Result<RsdpInfo, AcpiError> {
    if bytes.len() < 20 {
        return Err(AcpiError::TruncatedTable);
    }
    if bytes[0..8] != RSDP_SIGNATURE {
        return Err(AcpiError::InvalidSignature);
    }
    if !verify_checksum(&bytes[0..20]) {
        return Err(AcpiError::InvalidChecksum);
    }

    let mut oem_id = [0u8; 6];
    oem_id.copy_from_slice(&bytes[9..15]);
    let revision = bytes[15];
    let rsdt_phys = read_u32_le(bytes, 16);

    let mut xsdt_phys = 0u64;
    if revision >= 2 {
        if bytes.len() < 36 {
            return Err(AcpiError::TruncatedTable);
        }
        let ext_len = read_u32_le(bytes, 20) as usize;
        if ext_len < 36 || bytes.len() < ext_len {
            return Err(AcpiError::TruncatedTable);
        }
        if !verify_checksum(&bytes[0..ext_len]) {
            return Err(AcpiError::InvalidChecksum);
        }
        xsdt_phys = read_u64_le(bytes, 24);
    }

    if xsdt_phys == 0 && rsdt_phys == 0 {
        return Err(AcpiError::MissingRootSdt);
    }

    Ok(RsdpInfo {
        oem_id,
        revision,
        rsdt_phys,
        xsdt_phys,
    })
}

/// Parses SDT table entry physical addresses from an `XSDT` or `RSDT` byte slice.
pub fn parse_root_sdt_entries(table_bytes: &[u8], is_xsdt: bool) -> Result<Vec<u64>, AcpiError> {
    let hdr = SdtHeader::parse(table_bytes)?;
    let len = hdr.length as usize;
    if table_bytes.len() < len {
        return Err(AcpiError::TruncatedTable);
    }
    let expected_sig = if is_xsdt { *b"XSDT" } else { *b"RSDT" };
    if hdr.signature != expected_sig {
        return Err(AcpiError::InvalidSignature);
    }
    if !verify_checksum(&table_bytes[0..len]) {
        return Err(AcpiError::InvalidChecksum);
    }

    let entry_size = if is_xsdt { 8 } else { 4 };
    let payload = &table_bytes[SDT_HEADER_LEN..len];
    let count = payload.len() / entry_size;
    let mut entries = Vec::with_capacity(count);

    for i in 0..count {
        let off = i * entry_size;
        let addr = if is_xsdt {
            read_u64_le(payload, off)
        } else {
            read_u32_le(payload, off) as u64
        };
        if addr != 0 {
            entries.push(addr);
        }
    }

    Ok(entries)
}

/// Parses an ACPI MADT (`APIC`) table byte slice.
pub fn parse_madt_bytes(table_bytes: &[u8]) -> Result<MadtInfo, AcpiError> {
    let hdr = SdtHeader::parse(table_bytes)?;
    let len = hdr.length as usize;
    if table_bytes.len() < len || len < 44 {
        return Err(AcpiError::TruncatedTable);
    }
    if hdr.signature != *b"APIC" {
        return Err(AcpiError::InvalidSignature);
    }
    if !verify_checksum(&table_bytes[0..len]) {
        return Err(AcpiError::InvalidChecksum);
    }

    let mut info = MadtInfo {
        lapic_base: read_u32_le(table_bytes, 36) as u64,
        has_legacy_pic: (read_u32_le(table_bytes, 40) & 1) != 0,
        cpus: Vec::new(),
        ioapics: Vec::new(),
        isos: Vec::new(),
        lapic_nmis: Vec::new(),
    };

    let mut offset = 44usize;
    while offset + 2 <= len {
        let entry_type = table_bytes[offset];
        let record_len = table_bytes[offset + 1] as usize;
        if record_len < 2 || offset + record_len > len {
            break;
        }
        let rec = &table_bytes[offset..offset + record_len];

        match entry_type {
            // Type 0: Processor Local APIC
            0 if record_len >= 8 => {
                let flags = read_u32_le(rec, 4);
                info.cpus.push(MadtCpu {
                    acpi_processor_uid: rec[2] as u32,
                    apic_id: rec[3] as u32,
                    is_x2apic: false,
                    enabled: (flags & 1) != 0,
                    online_capable: (flags & 2) != 0,
                });
            }
            // Type 1: I/O APIC
            1 if record_len >= 12 => {
                info.ioapics.push(IoApicEntry {
                    id: rec[2],
                    mmio_base: read_u32_le(rec, 4),
                    gsi_base: read_u32_le(rec, 8),
                });
            }
            // Type 2: Interrupt Source Override
            2 if record_len >= 10 => {
                info.isos.push(InterruptSourceOverride {
                    bus_source: rec[2],
                    irq_source: rec[3],
                    gsi: read_u32_le(rec, 4),
                    flags: read_u16_le(rec, 8),
                });
            }
            // Type 4: Local APIC NMI
            4 if record_len >= 6 => {
                info.lapic_nmis.push(LocalApicNmi {
                    acpi_processor_uid: rec[2] as u32,
                    flags: read_u16_le(rec, 3),
                    lint: rec[5],
                    is_x2apic: false,
                });
            }
            // Type 5: Local APIC Address Override (64-bit)
            5 if record_len >= 12 => {
                info.lapic_base = read_u64_le(rec, 4);
            }
            // Type 9: Processor Local x2APIC
            9 if record_len >= 16 => {
                let flags = read_u32_le(rec, 8);
                info.cpus.push(MadtCpu {
                    acpi_processor_uid: read_u32_le(rec, 12),
                    apic_id: read_u32_le(rec, 4),
                    is_x2apic: true,
                    enabled: (flags & 1) != 0,
                    online_capable: (flags & 2) != 0,
                });
            }
            // Type 10: Local x2APIC NMI
            10 if record_len >= 12 => {
                info.lapic_nmis.push(LocalApicNmi {
                    acpi_processor_uid: read_u32_le(rec, 4),
                    flags: read_u16_le(rec, 2),
                    lint: rec[8],
                    is_x2apic: true,
                });
            }
            _ => {}
        }

        offset += record_len;
    }

    Ok(info)
}

/// Parses an ACPI MCFG (`MCFG`) table byte slice.
pub fn parse_mcfg_bytes(table_bytes: &[u8]) -> Result<McfgInfo, AcpiError> {
    let hdr = SdtHeader::parse(table_bytes)?;
    let len = hdr.length as usize;
    if table_bytes.len() < len || len < 44 {
        return Err(AcpiError::TruncatedTable);
    }
    if hdr.signature != *b"MCFG" {
        return Err(AcpiError::InvalidSignature);
    }
    if !verify_checksum(&table_bytes[0..len]) {
        return Err(AcpiError::InvalidChecksum);
    }

    let mut regions = Vec::new();
    let mut offset = 44usize;
    while offset + 16 <= len {
        let entry = &table_bytes[offset..offset + 16];
        regions.push(McfgRegion {
            base_address: read_u64_le(entry, 0),
            segment_group: read_u16_le(entry, 8),
            start_bus: entry[10],
            end_bus: entry[11],
        });
        offset += 16;
    }

    Ok(McfgInfo { regions })
}

/// Parses an ACPI FADT (`FACP`) table byte slice.
pub fn parse_fadt_bytes(table_bytes: &[u8]) -> Result<FadtInfo, AcpiError> {
    let hdr = SdtHeader::parse(table_bytes)?;
    let len = hdr.length as usize;
    if table_bytes.len() < len || len < 116 {
        return Err(AcpiError::TruncatedTable);
    }
    if hdr.signature != *b"FACP" {
        return Err(AcpiError::InvalidSignature);
    }
    if !verify_checksum(&table_bytes[0..len]) {
        return Err(AcpiError::InvalidChecksum);
    }

    let dsdt32 = read_u32_le(table_bytes, 40) as u64;
    let x_dsdt = if len >= 148 {
        read_u64_le(table_bytes, 140)
    } else {
        0
    };
    let dsdt_phys = if x_dsdt != 0 { x_dsdt } else { dsdt32 };

    let reset_reg = if len >= 128 {
        GenericAddress::parse(&table_bytes[116..128]).unwrap_or_default()
    } else {
        GenericAddress::default()
    };
    let reset_value = if len >= 129 { table_bytes[128] } else { 0 };

    let x_pm1a_cnt_blk = if len >= 184 {
        GenericAddress::parse(&table_bytes[172..184]).unwrap_or_default()
    } else {
        GenericAddress::default()
    };
    let x_pm1b_cnt_blk = if len >= 196 {
        GenericAddress::parse(&table_bytes[184..196]).unwrap_or_default()
    } else {
        GenericAddress::default()
    };

    Ok(FadtInfo {
        firmware_ctrl: read_u32_le(table_bytes, 36),
        dsdt_phys,
        preferred_pm_profile: table_bytes[45],
        sci_interrupt: read_u16_le(table_bytes, 46),
        smi_command_port: read_u32_le(table_bytes, 48),
        acpi_enable: table_bytes[52],
        acpi_disable: table_bytes[53],
        pm1a_cnt_blk: read_u32_le(table_bytes, 64),
        pm1b_cnt_blk: read_u32_le(table_bytes, 68),
        x_pm1a_cnt_blk,
        x_pm1b_cnt_blk,
        pm_tmr_blk: read_u32_le(table_bytes, 76),
        pm1_cnt_len: table_bytes[89],
        century_register: table_bytes[108],
        iapc_boot_arch: read_u16_le(table_bytes, 109),
        flags: read_u32_le(table_bytes, 112),
        reset_reg,
        reset_value,
        slp_typa: None,
        slp_typb: None,
    })
}

/// Scans DSDT/SSDT AML bytecode for the `_S5_` sleep package and extracts `(SLP_TYPa, SLP_TYPb)`.
pub fn extract_s5_sleep_types(aml: &[u8]) -> Option<(u16, u16)> {
    if aml.len() < 8 {
        return None;
    }

    for i in 0..aml.len().saturating_sub(6) {
        if &aml[i..i + 4] != b"_S5_" {
            continue;
        }
        // Validate NameOp (0x08) immediately before "_S5_" or "\\_S5_" when present.
        let valid_prefix = (i >= 1 && aml[i - 1] == 0x08)
            || (i >= 2 && aml[i - 2] == 0x08 && (aml[i - 1] == b'\\' || aml[i - 1] == b'^'));
        if !valid_prefix {
            continue;
        }

        let mut p = i + 4;
        // Expect PackageOp (0x12).
        if p >= aml.len() || aml[p] != 0x12 {
            continue;
        }
        p += 1;
        if p >= aml.len() {
            continue;
        }

        // Skip AML PkgLength (1 to 4 bytes; bits 7:6 encode additional byte count).
        let pkg_lead = aml[p];
        let pkg_len_bytes = ((pkg_lead >> 6) & 0x03) as usize + 1;
        p += pkg_len_bytes;
        // Skip NumElements byte.
        p += 1;
        if p >= aml.len() {
            continue;
        }

        let (slp_a, next_p) = parse_aml_integer(aml, p)?;
        let slp_b = if next_p < aml.len() {
            parse_aml_integer(aml, next_p).map(|(v, _)| v).unwrap_or(slp_a)
        } else {
            slp_a
        };
        return Some((slp_a, slp_b));
    }

    None
}

fn parse_aml_integer(aml: &[u8], pos: usize) -> Option<(u16, usize)> {
    if pos >= aml.len() {
        return None;
    }
    match aml[pos] {
        0x00 => Some((0, pos + 1)), // ZeroOp
        0x01 => Some((1, pos + 1)), // OneOp
        0x0A => {
            // BytePrefix
            if pos + 1 < aml.len() {
                Some((aml[pos + 1] as u16, pos + 2))
            } else {
                None
            }
        }
        0x0B => {
            // WordPrefix
            if pos + 2 < aml.len() {
                Some((read_u16_le(aml, pos + 1), pos + 3))
            } else {
                None
            }
        }
        0x0C => {
            // DWordPrefix
            if pos + 4 < aml.len() {
                Some((read_u32_le(aml, pos + 1) as u16, pos + 5))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parses an ACPI HPET (`HPET`) table byte slice.
pub fn parse_hpet_bytes(table_bytes: &[u8]) -> Result<HpetInfo, AcpiError> {
    let hdr = SdtHeader::parse(table_bytes)?;
    let len = hdr.length as usize;
    if table_bytes.len() < len || len < 56 {
        return Err(AcpiError::TruncatedTable);
    }
    if hdr.signature != *b"HPET" {
        return Err(AcpiError::InvalidSignature);
    }
    if !verify_checksum(&table_bytes[0..len]) {
        return Err(AcpiError::InvalidChecksum);
    }

    let block_id = read_u32_le(table_bytes, 36);
    let gas = GenericAddress::parse(&table_bytes[40..52]).ok_or(AcpiError::TruncatedTable)?;

    Ok(HpetInfo {
        hardware_rev_id: (block_id & 0xFF) as u8,
        comparator_count: (((block_id >> 8) & 0x1F) as u8).saturating_add(1),
        counter_64bit: ((block_id >> 13) & 1) != 0,
        legacy_replacement_capable: ((block_id >> 15) & 1) != 0,
        pci_vendor_id: ((block_id >> 16) & 0xFFFF) as u16,
        base_address: gas.address,
        address_space: gas.address_space,
        hpet_number: table_bytes[52],
        minimum_tick: read_u16_le(table_bytes, 53),
        page_protection: table_bytes[55],
    })
}

/// Abstraction for reading physical memory slices during ACPI table discovery.
///
/// Allows identical parsing logic on bare-metal HHDM memory and synthetic host unit-test buffers.
pub trait AcpiMemoryReader {
    /// Returns a slice of `len` bytes starting at physical address `phys_addr`, if readable.
    fn read_phys(&self, phys_addr: u64, len: usize) -> Option<&[u8]>;
}

/// Bare-metal HHDM physical memory reader (`virt = hhdm_offset + phys`).
pub struct HhdmAcpiReader {
    pub hhdm_offset: u64,
}

impl AcpiMemoryReader for HhdmAcpiReader {
    fn read_phys(&self, phys_addr: u64, len: usize) -> Option<&[u8]> {
        if phys_addr == 0 || len == 0 {
            return None;
        }
        let virt = self.hhdm_offset.checked_add(phys_addr)?;
        // Safety: Caller of `parse_from_rsdp` guarantees HHDM maps all firmware ACPI tables.
        Some(unsafe { core::slice::from_raw_parts(virt as *const u8, len) })
    }
}

/// Parses all supported ACPI tables starting from `rsdp_phys` via a physical memory reader.
pub fn parse_with_reader<R: AcpiMemoryReader>(
    rsdp_phys: u64,
    reader: &R,
) -> Result<AcpiTables, AcpiError> {
    if rsdp_phys == 0 {
        return Err(AcpiError::NullRsdp);
    }

    // Read ACPI 1.0 20-byte header first to check revision.
    let rsdp_v1 = reader
        .read_phys(rsdp_phys, 20)
        .ok_or(AcpiError::MemoryReadFailed)?;
    if rsdp_v1[0..8] != RSDP_SIGNATURE {
        return Err(AcpiError::InvalidSignature);
    }

    let rsdp = if rsdp_v1[15] >= 2 {
        let rsdp_hdr2 = reader
            .read_phys(rsdp_phys, 36)
            .ok_or(AcpiError::MemoryReadFailed)?;
        let ext_len = read_u32_le(rsdp_hdr2, 20) as usize;
        if ext_len < 36 || ext_len > 256 {
            return Err(AcpiError::TruncatedTable);
        }
        let full = reader
            .read_phys(rsdp_phys, ext_len)
            .ok_or(AcpiError::MemoryReadFailed)?;
        parse_rsdp_bytes(full)?
    } else {
        parse_rsdp_bytes(rsdp_v1)?
    };

    let entry_addrs = if rsdp.uses_xsdt() {
        match read_sdt_table(reader, rsdp.xsdt_phys)
            .and_then(|raw| parse_root_sdt_entries(raw, true))
        {
            Ok(entries) => entries,
            Err(err) if rsdp.rsdt_phys != 0 => {
                let raw = read_sdt_table(reader, rsdp.rsdt_phys as u64)?;
                parse_root_sdt_entries(raw, false).map_err(|_| err)?
            }
            Err(err) => return Err(err),
        }
    } else {
        let raw = read_sdt_table(reader, rsdp.rsdt_phys as u64)?;
        parse_root_sdt_entries(raw, false)?
    };

    let mut tables = AcpiTables {
        rsdp,
        madt: None,
        mcfg: None,
        fadt: None,
        hpet: None,
        table_signatures: Vec::with_capacity(entry_addrs.len()),
    };

    let mut ssdt_s5: Option<(u16, u16)> = None;

    for addr in entry_addrs {
        let Ok(raw) = read_sdt_table(reader, addr) else {
            continue;
        };
        let Ok(hdr) = SdtHeader::parse(raw) else {
            continue;
        };
        tables.table_signatures.push(hdr.signature);

        match &hdr.signature {
            b"APIC" => {
                if let Ok(madt) = parse_madt_bytes(raw) {
                    tables.madt = Some(madt);
                }
            }
            b"MCFG" => {
                if let Ok(mcfg) = parse_mcfg_bytes(raw) {
                    tables.mcfg = Some(mcfg);
                }
            }
            b"FACP" => {
                if let Ok(mut fadt) = parse_fadt_bytes(raw) {
                    if fadt.dsdt_phys != 0 {
                        if let Ok(dsdt_raw) = read_sdt_table(reader, fadt.dsdt_phys) {
                            if verify_checksum(dsdt_raw) {
                                if let Some((a, b)) = extract_s5_sleep_types(&dsdt_raw[SDT_HEADER_LEN..]) {
                                    fadt.slp_typa = Some(a);
                                    fadt.slp_typb = Some(b);
                                }
                            }
                        }
                    }
                    tables.fadt = Some(fadt);
                }
            }
            b"HPET" => {
                if let Ok(hpet) = parse_hpet_bytes(raw) {
                    tables.hpet = Some(hpet);
                }
            }
            b"SSDT" => {
                if ssdt_s5.is_none() && verify_checksum(raw) && raw.len() > SDT_HEADER_LEN {
                    ssdt_s5 = extract_s5_sleep_types(&raw[SDT_HEADER_LEN..]);
                }
            }
            _ => {}
        }
    }

    // Some firmware places `_S5_` in an SSDT rather than DSDT.
    if let (Some(fadt), Some((a, b))) = (tables.fadt.as_mut(), ssdt_s5) {
        if fadt.slp_typa.is_none() {
            fadt.slp_typa = Some(a);
            fadt.slp_typb = Some(b);
        }
    }

    Ok(tables)
}

fn read_sdt_table<'a, R: AcpiMemoryReader>(
    reader: &'a R,
    phys_addr: u64,
) -> Result<&'a [u8], AcpiError> {
    let hdr_bytes = reader
        .read_phys(phys_addr, SDT_HEADER_LEN)
        .ok_or(AcpiError::MemoryReadFailed)?;
    let hdr = SdtHeader::parse(hdr_bytes)?;
    let total_len = hdr.length as usize;
    // Sanity cap (4 MiB) prevents absurd reads on corrupt pointers.
    if total_len < SDT_HEADER_LEN || total_len > 4 * 1024 * 1024 {
        return Err(AcpiError::TruncatedTable);
    }
    reader
        .read_phys(phys_addr, total_len)
        .ok_or(AcpiError::MemoryReadFailed)
}

/// Parses native ACPI 1.0/2.0+ tables from physical address `rsdp_phys` mapped via `hhdm_offset`.
///
/// # Safety
/// `hhdm_offset` must be the active Higher-Half Direct Map offset mapping physical memory
/// containing the RSDP, XSDT/RSDT, and referenced ACPI tables.
pub unsafe fn parse_from_rsdp(rsdp_phys: u64, hhdm_offset: u64) -> Result<AcpiTables, AcpiError> {
    let reader = HhdmAcpiReader { hhdm_offset };
    parse_with_reader(rsdp_phys, &reader)
}

/// Performs a clean ACPI S5 power-off using FADT `PM1a_CNT_BLK`/`SLP_TYPa`, with
/// QEMU (`0x604`), Bochs/VMware (`0xB004`), and VirtualBox (`0x4004`) fallbacks.
///
/// # Safety
/// Directly writes ACPI power management I/O ports / MMIO registers to power down the machine.
pub unsafe fn acpi_shutdown(fadt: Option<&FadtInfo>, hhdm_offset: u64) {
    const SLP_EN: u16 = 1 << 13;

    if let Some(fadt) = fadt {
        // Transition into ACPI mode via SMI command port if not already enabled.
        let pm1a = fadt.effective_pm1a_cnt();
        if fadt.smi_command_port != 0 && fadt.acpi_enable != 0 && pm1a.is_present() {
            let sci_en = read_gas_u16(&pm1a, hhdm_offset) & 1;
            if sci_en == 0 {
                io::outb(fadt.smi_command_port as u16, fadt.acpi_enable);
                for _ in 0..10_000 {
                    if (read_gas_u16(&pm1a, hhdm_offset) & 1) != 0 {
                        break;
                    }
                    io::io_wait();
                }
            }
        }

        let slp_a = fadt.slp_typa.unwrap_or(5);
        let cmd_a = ((slp_a & 0x7) << 10) | SLP_EN;
        if pm1a.is_present() {
            write_gas_u16(&pm1a, hhdm_offset, cmd_a);
        }

        let pm1b = fadt.effective_pm1b_cnt();
        if pm1b.is_present() {
            let slp_b = fadt.slp_typb.unwrap_or(slp_a);
            let cmd_b = ((slp_b & 0x7) << 10) | SLP_EN;
            write_gas_u16(&pm1b, hhdm_offset, cmd_b);
        }
    }

    // QEMU Q35 / modern ACPI power-off port
    io::outw(0x0604, 0x2000);
    // Bochs / QEMU PIIX4 / VMware power-off port
    io::outw(0xB004, 0x2000);
    // VirtualBox ACPI power-off port
    io::outw(0x4004, 0x3400);
}

/// Performs a clean system reboot using ACPI FADT `RESET_REG`, PCI `0xCF9` hard reset,
/// 8042 PS/2 keyboard reset (`0x64` -> `0xFE`), and port `0x92` fast reset fallbacks.
///
/// # Safety
/// Directly resets the system hardware.
pub unsafe fn acpi_reboot(fadt: Option<&FadtInfo>, hhdm_offset: u64) {
    // 1. ACPI 2.0+ FADT Reset Register
    if let Some(fadt) = fadt {
        if fadt.has_reset_reg() {
            match fadt.reset_reg.address_space {
                GAS_SYSTEM_IO => {
                    io::outb(fadt.reset_reg.address as u16, fadt.reset_value);
                }
                GAS_SYSTEM_MEMORY => {
                    io::mmio_write_u8(
                        hhdm_offset.wrapping_add(fadt.reset_reg.address),
                        fadt.reset_value,
                    );
                }
                GAS_PCI_CONFIG => {
                    let dev = ((fadt.reset_reg.address >> 32) & 0x1F) as u32;
                    let func = ((fadt.reset_reg.address >> 16) & 0x07) as u32;
                    let reg = (fadt.reset_reg.address & 0xFF) as u32;
                    let addr = 0x8000_0000 | (dev << 11) | (func << 8) | (reg & 0xFC);
                    io::outl(0x0CF8, addr);
                    io::outb(0x0CFC + (reg as u16 & 3), fadt.reset_value);
                }
                _ => {}
            }
            for _ in 0..10_000 {
                io::io_wait();
            }
        }
    }

    // 2. PCI Reset Control Register (0xCF9) — Intel 6-Series+ / ICH9 / AMD SB950 / FCH / Q35 / VMware
    let prev = io::inb(0x0CF9) & !0x06;
    io::outb(0x0CF9, prev | 0x02); // System reset prepare
    io::io_wait();
    io::outb(0x0CF9, prev | 0x06); // Full CPU + platform hard reset
    for _ in 0..10_000 {
        io::io_wait();
    }

    // 3. 8042 PS/2 Keyboard Controller CPU Reset Pulse (0x64 -> 0xFE)
    for _ in 0..100_000 {
        if (io::inb(0x64) & 0x02) == 0 {
            break;
        }
        io::cpu_pause();
    }
    io::outb(0x64, 0xFE);
    for _ in 0..10_000 {
        io::io_wait();
    }

    // 4. Fast A20/Init port 0x92 fallback
    let p92 = io::inb(0x92);
    io::outb(0x92, p92 | 0x01);
}

unsafe fn read_gas_u16(gas: &GenericAddress, hhdm_offset: u64) -> u16 {
    match gas.address_space {
        GAS_SYSTEM_IO => io::inw(gas.address as u16),
        GAS_SYSTEM_MEMORY => io::mmio_read_u16(hhdm_offset.wrapping_add(gas.address)),
        _ => 0,
    }
}

unsafe fn write_gas_u16(gas: &GenericAddress, hhdm_offset: u64, value: u16) {
    match gas.address_space {
        GAS_SYSTEM_IO => io::outw(gas.address as u16, value),
        GAS_SYSTEM_MEMORY => io::mmio_write_u16(hhdm_offset.wrapping_add(gas.address), value),
        _ => {}
    }
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
        bytes[off + 4],
        bytes[off + 5],
        bytes[off + 6],
        bytes[off + 7],
    ])
}
