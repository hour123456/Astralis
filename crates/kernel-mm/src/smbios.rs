//! Complete SMBIOS 2.x (`_SM_`) and SMBIOS 3.x (`_SM3_`) DMI Table Parser.
//!
//! Decodes firmware, system platform, motherboard/baseboard, physical memory array, and
//! per-DIMM memory specifications (DDR3 / DDR3L / DDR4 / LPDDR4 / DDR5 / LPDDR5, including
//! 32-bit extended DIMM sizes `>= 32 GiB` and extended speeds `>= 65535 MT/s`) into
//! [`astralis_abi::MemoryDimmInfo`] and structured platform metadata for Device Manager,
//! Task Manager, and hardware telemetry.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use astralis_abi::MemoryDimmInfo;

/// SMBIOS 2.x Entry Point anchor (`"_SM_"`).
pub const SMBIOS2_ANCHOR: &[u8; 4] = b"_SM_";
/// SMBIOS 2.x Intermediate DMI anchor (`"_DMI_"`).
pub const SMBIOS2_INTERMEDIATE_ANCHOR: &[u8; 5] = b"_DMI_";
/// SMBIOS 3.x 64-bit Entry Point anchor (`"_SM3_"`).
pub const SMBIOS3_ANCHOR: &[u8; 5] = b"_SM3_";

/// Maximum table size accepted from firmware pointers (16 MiB safety cap).
const MAX_SMBIOS_TABLE_LEN: usize = 16 * 1024 * 1024;

// SMBIOS Structure Type IDs (DMTF DSP0134).
pub const TYPE_BIOS_INFO: u8 = 0;
pub const TYPE_SYSTEM_INFO: u8 = 1;
pub const TYPE_BASEBOARD_INFO: u8 = 2;
pub const TYPE_MEMORY_ARRAY: u8 = 16;
pub const TYPE_MEMORY_DEVICE: u8 = 17;
pub const TYPE_END_OF_TABLE: u8 = 127;

// SMBIOS Type 17 Memory Type codes (DMTF DSP0134 Table 77).
pub const MEM_TYPE_OTHER: u8 = 0x01;
pub const MEM_TYPE_UNKNOWN: u8 = 0x02;
pub const MEM_TYPE_DRAM: u8 = 0x03;
pub const MEM_TYPE_SDRAM: u8 = 0x0F;
pub const MEM_TYPE_DDR: u8 = 0x12;
pub const MEM_TYPE_DDR2: u8 = 0x13;
pub const MEM_TYPE_DDR2_FBDIMM: u8 = 0x14;
pub const MEM_TYPE_DDR3: u8 = 0x18;
pub const MEM_TYPE_FBD2: u8 = 0x19;
pub const MEM_TYPE_DDR4: u8 = 0x1A;
pub const MEM_TYPE_LPDDR: u8 = 0x1B;
pub const MEM_TYPE_LPDDR2: u8 = 0x1C;
pub const MEM_TYPE_LPDDR3: u8 = 0x1D;
pub const MEM_TYPE_LPDDR4: u8 = 0x1E;
pub const MEM_TYPE_LOGICAL_NVDIMM: u8 = 0x1F;
pub const MEM_TYPE_HBM: u8 = 0x20;
pub const MEM_TYPE_HBM2: u8 = 0x21;
pub const MEM_TYPE_DDR5: u8 = 0x22;
pub const MEM_TYPE_LPDDR5: u8 = 0x23;
pub const MEM_TYPE_HBM3: u8 = 0x24;

/// Parsed SMBIOS 2.x or 3.x Entry Point Structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmbiosEntryPoint {
    /// `true` for SMBIOS 3.x (`_SM3_`), `false` for SMBIOS 2.x (`_SM_`).
    pub is_smbios3: bool,
    pub major_version: u8,
    pub minor_version: u8,
    pub docrev: u8,
    /// Physical address of the SMBIOS structure table.
    pub table_phys_addr: u64,
    /// Exact (2.x) or maximum (3.x) byte length of the structure table.
    pub table_length: usize,
    /// Total structure count (`Some(n)` for SMBIOS 2.x, `None` for SMBIOS 3.x).
    pub structure_count: Option<usize>,
}

/// Type 0 — BIOS / UEFI Firmware Information.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BiosInfo {
    pub vendor: String,
    pub version: String,
    pub release_date: String,
    pub uefi_supported: bool,
    pub is_virtual_machine: bool,
}

/// Type 1 — System Manufacturer / Product Information.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SystemInfo {
    pub manufacturer: String,
    pub product_name: String,
    pub version: String,
    pub serial_number: String,
    pub uuid: [u8; 16],
    pub sku_number: String,
    pub family: String,
}

/// Type 2 — Baseboard / Motherboard Information.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaseboardInfo {
    pub manufacturer: String,
    pub product: String,
    pub version: String,
    pub serial_number: String,
    pub asset_tag: String,
    pub chassis_location: String,
}

/// Type 16 — Physical Memory Array Information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryArrayInfo {
    pub handle: u16,
    pub location: u8,
    pub use_kind: u8,
    pub ecc_type: u8,
    /// Maximum supported capacity of the memory array in bytes.
    pub max_capacity_bytes: u64,
    /// Total physical DIMM slots on the board for this array.
    pub num_memory_devices: u16,
}

impl MemoryArrayInfo {
    /// Human-readable ECC error correction capability string.
    pub const fn ecc_description(&self) -> &'static str {
        match self.ecc_type {
            0x03 => "None",
            0x04 => "Parity",
            0x05 => "Single-bit ECC",
            0x06 => "Multi-bit ECC",
            0x07 => "CRC",
            _ => "Unknown",
        }
    }
}

/// Complete parsed SMBIOS hardware & memory telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SmbiosInfo {
    pub major_version: u8,
    pub minor_version: u8,
    pub is_smbios3: bool,
    pub bios: Option<BiosInfo>,
    pub system: Option<SystemInfo>,
    pub baseboard: Option<BaseboardInfo>,
    pub memory_arrays: Vec<MemoryArrayInfo>,
    /// Populated memory modules (`size_mib > 0`), ready for `HardwareInventory.dimms`.
    pub dimms: Vec<MemoryDimmInfo>,
    /// All Type 17 memory device slots (including unpopulated empty slots with `size_mib == 0`).
    pub all_slots: Vec<MemoryDimmInfo>,
    /// Total SMBIOS structures walked.
    pub parsed_structure_count: usize,
}

impl SmbiosInfo {
    /// Parses SMBIOS 2.x or 3.x tables directly from a physical Entry Point address via HHDM.
    ///
    /// # Safety
    /// - `smbios_eps_phys` must be a valid physical address (or `0` to return `None`).
    /// - Both the Entry Point Structure and the referenced structure table must be readable
    ///   through `hhdm_offset + phys`.
    pub unsafe fn parse_from_phys(smbios_eps_phys: u64, hhdm_offset: u64) -> Option<Self> {
        if smbios_eps_phys == 0 {
            return None;
        }
        // Both SMBIOS 2.x (31B) and SMBIOS 3.x (24B) entry points fit within 32 bytes.
        let eps_ptr = hhdm_offset.wrapping_add(smbios_eps_phys) as *const u8;
        let eps_bytes = core::slice::from_raw_parts(eps_ptr, 32);
        let entry = parse_entry_point(eps_bytes)?;

        if entry.table_phys_addr == 0
            || entry.table_length == 0
            || entry.table_length > MAX_SMBIOS_TABLE_LEN
        {
            return None;
        }

        let table_ptr = hhdm_offset.wrapping_add(entry.table_phys_addr) as *const u8;
        let table_bytes = core::slice::from_raw_parts(table_ptr, entry.table_length);
        Some(parse_table(table_bytes, &entry))
    }

    /// Returns the total installed physical memory across all populated DIMMs in MiB.
    pub fn total_installed_mib(&self) -> u64 {
        self.dimms
            .iter()
            .fold(0u64, |acc, d| acc.saturating_add(d.size_mib))
    }

    /// Returns the total number of physical DIMM slots reported by Type 16 or Type 17.
    pub fn total_dimm_slots(&self) -> usize {
        let from_arrays: usize = self
            .memory_arrays
            .iter()
            .map(|a| a.num_memory_devices as usize)
            .sum();
        from_arrays.max(self.all_slots.len())
    }

    /// Returns the number of empty/unpopulated DIMM slots.
    pub fn empty_dimm_slots(&self) -> usize {
        self.total_dimm_slots().saturating_sub(self.dimms.len())
    }

    /// Detects well-known hypervisors / virtual platforms from Type 0/1/2 strings
    /// (VMware Virtual Platform, QEMU, VirtualBox, Hyper-V, KVM). Returns `None` on bare metal.
    pub fn detect_hypervisor(&self) -> Option<String> {
        let mut combined = String::new();
        if let Some(sys) = &self.system {
            combined.push_str(&sys.manufacturer);
            combined.push(' ');
            combined.push_str(&sys.product_name);
            combined.push(' ');
        }
        if let Some(board) = &self.baseboard {
            combined.push_str(&board.manufacturer);
            combined.push(' ');
            combined.push_str(&board.product);
            combined.push(' ');
        }
        if let Some(bios) = &self.bios {
            combined.push_str(&bios.vendor);
            combined.push(' ');
            combined.push_str(&bios.version);
        }

        let lower = combined.to_ascii_lowercase();
        if lower.contains("vmware") {
            return Some(String::from("VMware Virtual Platform"));
        }
        if lower.contains("qemu") || lower.contains("standard pc (q35") || lower.contains("standard pc (i440fx") {
            return Some(String::from("QEMU"));
        }
        if lower.contains("virtualbox") || lower.contains("innotek") {
            return Some(String::from("VirtualBox"));
        }
        if lower.contains("hyper-v")
            || (lower.contains("microsoft") && lower.contains("virtual machine"))
        {
            return Some(String::from("Hyper-V"));
        }
        if lower.contains("kvm") {
            return Some(String::from("KVM"));
        }
        if lower.contains("bochs") {
            return Some(String::from("Bochs"));
        }
        if self.bios.as_ref().map_or(false, |b| b.is_virtual_machine) {
            return Some(String::from("Virtual Machine"));
        }
        None
    }

    /// Formats a clean human-readable motherboard / platform model string for Device Manager.
    pub fn motherboard_summary(&self) -> String {
        if let Some(board) = &self.baseboard {
            let m = board.manufacturer.trim();
            let p = board.product.trim();
            if !m.is_empty() && !p.is_empty() {
                return format!("{m} {p}");
            }
            if !p.is_empty() {
                return p.to_string();
            }
        }
        if let Some(sys) = &self.system {
            let m = sys.manufacturer.trim();
            let p = sys.product_name.trim();
            if !m.is_empty() && !p.is_empty() {
                return format!("{m} {p}");
            }
            if !p.is_empty() {
                return p.to_string();
            }
        }
        String::from("Unknown Motherboard")
    }

    /// Formats a concise BIOS / UEFI firmware version banner.
    pub fn firmware_summary(&self) -> String {
        if let Some(bios) = &self.bios {
            let v = bios.vendor.trim();
            let ver = bios.version.trim();
            let date = bios.release_date.trim();
            match (v.is_empty(), ver.is_empty(), date.is_empty()) {
                (false, false, false) => format!("{v} {ver} ({date})"),
                (false, false, true) => format!("{v} {ver}"),
                (false, true, _) => v.to_string(),
                (true, false, _) => ver.to_string(),
                (true, true, _) => String::from("Unknown Firmware"),
            }
        } else {
            String::from("Unknown Firmware")
        }
    }
}

/// Computes an 8-bit wrapping checksum over `bytes`. Valid SMBIOS headers sum to `0`.
#[inline]
pub fn verify_checksum(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)) == 0
}

/// Parses and checksum-verifies an SMBIOS 3.x (`_SM3_`) or SMBIOS 2.x (`_SM_`) Entry Point Structure.
pub fn parse_entry_point(eps_bytes: &[u8]) -> Option<SmbiosEntryPoint> {
    // Check SMBIOS 3.x first (`_SM3_`, 24 bytes).
    if eps_bytes.len() >= 24 && &eps_bytes[0..5] == SMBIOS3_ANCHOR {
        let ep_len = eps_bytes[6] as usize;
        if ep_len < 24 || ep_len > eps_bytes.len() {
            return None;
        }
        if !verify_checksum(&eps_bytes[..ep_len]) {
            return None;
        }
        let major_version = eps_bytes[7];
        let minor_version = eps_bytes[8];
        let docrev = eps_bytes[9];
        let table_length = read_u32_le(eps_bytes, 12)? as usize;
        let table_phys_addr = read_u64_le(eps_bytes, 16)?;
        return Some(SmbiosEntryPoint {
            is_smbios3: true,
            major_version,
            minor_version,
            docrev,
            table_phys_addr,
            table_length,
            structure_count: None,
        });
    }

    // Check SMBIOS 2.x (`_SM_`, 31 bytes + `_DMI_` intermediate anchor at offset 16).
    if eps_bytes.len() >= 31 && &eps_bytes[0..4] == SMBIOS2_ANCHOR {
        let ep_len = eps_bytes[5] as usize;
        if ep_len < 31 || ep_len > eps_bytes.len() {
            return None;
        }
        if !verify_checksum(&eps_bytes[..ep_len]) {
            return None;
        }
        if &eps_bytes[16..21] != SMBIOS2_INTERMEDIATE_ANCHOR {
            return None;
        }
        if !verify_checksum(&eps_bytes[16..31]) {
            return None;
        }
        let major_version = eps_bytes[6];
        let minor_version = eps_bytes[7];
        let table_length = read_u16_le(eps_bytes, 22)? as usize;
        let table_phys_addr = read_u32_le(eps_bytes, 24)? as u64;
        let structure_count = read_u16_le(eps_bytes, 28)? as usize;
        return Some(SmbiosEntryPoint {
            is_smbios3: false,
            major_version,
            minor_version,
            docrev: 0,
            table_phys_addr,
            table_length,
            structure_count: Some(structure_count),
        });
    }

    None
}

/// Parses an SMBIOS structure table slice using metadata from a verified [`SmbiosEntryPoint`].
pub fn parse_table(table_bytes: &[u8], entry: &SmbiosEntryPoint) -> SmbiosInfo {
    let mut info = parse_table_raw(table_bytes, entry.structure_count);
    info.major_version = entry.major_version;
    info.minor_version = entry.minor_version;
    info.is_smbios3 = entry.is_smbios3;
    info
}

/// Parses a raw SMBIOS structure table byte slice (useful directly in host tests or BIOS scans).
pub fn parse_table_raw(table_bytes: &[u8], max_structures: Option<usize>) -> SmbiosInfo {
    let mut info = SmbiosInfo::default();
    let mut offset = 0usize;

    while offset + 4 <= table_bytes.len() {
        if let Some(limit) = max_structures {
            if info.parsed_structure_count >= limit {
                break;
            }
        }

        let struct_type = table_bytes[offset];
        let formatted_len = table_bytes[offset + 1] as usize;
        let handle = match read_u16_le(table_bytes, offset + 2) {
            Some(h) => h,
            None => break,
        };

        if formatted_len < 4 || offset + formatted_len > table_bytes.len() {
            break;
        }

        let formatted = &table_bytes[offset..offset + formatted_len];
        let str_start = offset + formatted_len;

        // Locate the double-NUL (`0x00, 0x00`) terminator of the unformatted string-set area.
        let Some((strings_slice, next_offset)) = find_string_section(table_bytes, str_start) else {
            break;
        };

        info.parsed_structure_count += 1;

        match struct_type {
            TYPE_BIOS_INFO => {
                info.bios = Some(parse_type0_bios(formatted, strings_slice));
            }
            TYPE_SYSTEM_INFO => {
                info.system = Some(parse_type1_system(formatted, strings_slice));
            }
            TYPE_BASEBOARD_INFO => {
                info.baseboard = Some(parse_type2_baseboard(formatted, strings_slice));
            }
            TYPE_MEMORY_ARRAY => {
                if let Some(arr) = parse_type16_memory_array(formatted, handle) {
                    info.memory_arrays.push(arr);
                }
            }
            TYPE_MEMORY_DEVICE => {
                if let Some(dimm) = parse_type17_memory_device(formatted, strings_slice) {
                    if dimm.size_mib > 0 {
                        info.dimms.push(dimm.clone());
                    }
                    info.all_slots.push(dimm);
                }
            }
            TYPE_END_OF_TABLE => {
                break;
            }
            _ => {}
        }

        offset = next_offset;
    }

    info
}

/// Decodes a DMTF SMBIOS Type 17 Memory Type code (with DDR3L / DDR3U voltage & part-number
/// disambiguation) into a display string.
pub fn decode_memory_type(
    type_code: u8,
    min_voltage_mv: u16,
    max_voltage_mv: u16,
    configured_voltage_mv: u16,
    part_number: &str,
) -> &'static str {
    match type_code {
        MEM_TYPE_OTHER => "Other",
        MEM_TYPE_UNKNOWN => "Unknown",
        MEM_TYPE_DRAM => "DRAM",
        MEM_TYPE_SDRAM => "SDRAM",
        MEM_TYPE_DDR => "DDR",
        MEM_TYPE_DDR2 => "DDR2",
        MEM_TYPE_DDR2_FBDIMM => "DDR2 FB-DIMM",
        MEM_TYPE_DDR3 => {
            // DDR3L operates at 1.35V (1350 mV); DDR3U operates at 1.25V (1250 mV); standard DDR3 is 1.50V.
            let is_low_voltage = (1280..=1400).contains(&configured_voltage_mv)
                || (configured_voltage_mv == 0
                    && (1280..=1400).contains(&min_voltage_mv)
                    && (max_voltage_mv == 0 || max_voltage_mv <= 1500));
            let is_ultra_low = (1200..=1279).contains(&configured_voltage_mv);
            let upper = part_number.to_ascii_uppercase();
            if is_ultra_low || upper.contains("DDR3U") || upper.contains("PC3U") {
                "DDR3U"
            } else if is_low_voltage || upper.contains("DDR3L") || upper.contains("PC3L") {
                "DDR3L"
            } else {
                "DDR3"
            }
        }
        MEM_TYPE_FBD2 => "FBD2",
        MEM_TYPE_DDR4 => "DDR4",
        MEM_TYPE_LPDDR => "LPDDR",
        MEM_TYPE_LPDDR2 => "LPDDR2",
        MEM_TYPE_LPDDR3 => "LPDDR3",
        MEM_TYPE_LPDDR4 => "LPDDR4",
        MEM_TYPE_LOGICAL_NVDIMM => "Logical NVDIMM",
        MEM_TYPE_HBM => "HBM",
        MEM_TYPE_HBM2 => "HBM2",
        MEM_TYPE_DDR5 => "DDR5",
        MEM_TYPE_LPDDR5 => "LPDDR5",
        MEM_TYPE_HBM3 => "HBM3",
        _ => "Unknown",
    }
}

// ============================================================================
// Internal Structure Parsers
// ============================================================================

fn parse_type0_bios(formatted: &[u8], strings: &[u8]) -> BiosInfo {
    let vendor = get_string_opt(formatted, 0x04, strings);
    let version = get_string_opt(formatted, 0x05, strings);
    let release_date = get_string_opt(formatted, 0x08, strings);
    let ext2 = formatted.get(0x13).copied().unwrap_or(0);
    BiosInfo {
        vendor,
        version,
        release_date,
        uefi_supported: (ext2 & (1 << 3)) != 0,
        is_virtual_machine: (ext2 & (1 << 4)) != 0,
    }
}

fn parse_type1_system(formatted: &[u8], strings: &[u8]) -> SystemInfo {
    let mut uuid = [0u8; 16];
    if formatted.len() >= 0x18 {
        uuid.copy_from_slice(&formatted[0x08..0x18]);
    }
    SystemInfo {
        manufacturer: get_string_opt(formatted, 0x04, strings),
        product_name: get_string_opt(formatted, 0x05, strings),
        version: get_string_opt(formatted, 0x06, strings),
        serial_number: get_string_opt(formatted, 0x07, strings),
        uuid,
        sku_number: get_string_opt(formatted, 0x19, strings),
        family: get_string_opt(formatted, 0x1A, strings),
    }
}

fn parse_type2_baseboard(formatted: &[u8], strings: &[u8]) -> BaseboardInfo {
    BaseboardInfo {
        manufacturer: get_string_opt(formatted, 0x04, strings),
        product: get_string_opt(formatted, 0x05, strings),
        version: get_string_opt(formatted, 0x06, strings),
        serial_number: get_string_opt(formatted, 0x07, strings),
        asset_tag: get_string_opt(formatted, 0x08, strings),
        chassis_location: get_string_opt(formatted, 0x0A, strings),
    }
}

fn parse_type16_memory_array(formatted: &[u8], handle: u16) -> Option<MemoryArrayInfo> {
    if formatted.len() < 0x0F {
        return None;
    }
    let location = formatted[0x04];
    let use_kind = formatted[0x05];
    let ecc_type = formatted[0x06];
    let max_cap_kb = read_u32_le(formatted, 0x07)?;
    let num_memory_devices = read_u16_le(formatted, 0x0D)?;

    let max_capacity_bytes = if max_cap_kb == 0x8000_0000 && formatted.len() >= 0x17 {
        read_u64_le(formatted, 0x0F).unwrap_or(0)
    } else {
        (max_cap_kb as u64).saturating_mul(1024)
    };

    Some(MemoryArrayInfo {
        handle,
        location,
        use_kind,
        ecc_type,
        max_capacity_bytes,
        num_memory_devices,
    })
}

fn parse_type17_memory_device(formatted: &[u8], strings: &[u8]) -> Option<MemoryDimmInfo> {
    // Minimum SMBIOS 2.1 Type 17 formatted length is 0x15 (21 bytes).
    if formatted.len() < 0x15 {
        return None;
    }

    let raw_size = read_u16_le(formatted, 0x0C)?;
    let size_mib = if raw_size == 0x0000 || raw_size == 0xFFFF {
        0u64
    } else if raw_size == 0x7FFF {
        // Extended 32-bit size at offset 0x1C..0x20 (bits 30..0 in MiB) for >= 32 GiB DIMMs.
        if formatted.len() >= 0x20 {
            let ext = read_u32_le(formatted, 0x1C).unwrap_or(0) & 0x7FFF_FFFF;
            ext as u64
        } else {
            0
        }
    } else if (raw_size & 0x8000) != 0 {
        // Granularity bit 15 set => value is in KiB.
        ((raw_size & 0x7FFF) as u64) / 1024
    } else {
        // Granularity bit 15 clear => value is in MiB.
        raw_size as u64
    };

    let dev_locator = get_string_opt(formatted, 0x10, strings);
    let bank_locator = get_string_opt(formatted, 0x11, strings);
    let slot_locator = if !dev_locator.is_empty() {
        dev_locator
    } else {
        bank_locator
    };

    let mem_type_code = formatted[0x12];

    // Rated speed (0x15..0x17) + SMBIOS 3.3+ Extended Speed (0x54..0x58).
    let rated_speed: u32 = match read_u16_le(formatted, 0x15) {
        Some(0xFFFF) => read_u32_le(formatted, 0x54).unwrap_or(0),
        Some(s) => s as u32,
        None => 0,
    };

    // Configured memory speed (0x20..0x22) + SMBIOS 3.3+ Extended Configured Speed (0x58..0x5C).
    let configured_speed: u32 = match read_u16_le(formatted, 0x20) {
        Some(0xFFFF) => read_u32_le(formatted, 0x58).unwrap_or(0),
        Some(s) => s as u32,
        None => 0,
    };

    let speed_mts = if configured_speed != 0 {
        configured_speed
    } else {
        rated_speed
    };

    let manufacturer = get_string_opt(formatted, 0x17, strings);
    let part_number = get_string_opt(formatted, 0x1A, strings);

    let min_voltage_mv = read_u16_le(formatted, 0x22).unwrap_or(0);
    let max_voltage_mv = read_u16_le(formatted, 0x24).unwrap_or(0);
    let configured_voltage_mv = read_u16_le(formatted, 0x26).unwrap_or(0);

    let memory_type = String::from(decode_memory_type(
        mem_type_code,
        min_voltage_mv,
        max_voltage_mv,
        configured_voltage_mv,
        &part_number,
    ));

    Some(MemoryDimmInfo {
        slot_locator,
        memory_type,
        size_mib,
        speed_mts,
        manufacturer,
        part_number,
    })
}

/// Locates the end of an SMBIOS structure's unformatted string-set section (terminated by `0x00, 0x00`).
/// Returns `(strings_slice, next_struct_offset)`.
fn find_string_section(table: &[u8], start: usize) -> Option<(&[u8], usize)> {
    if start + 2 > table.len() {
        return None;
    }
    // Per DMTF DSP0134, a structure with zero strings has two immediate NUL bytes.
    if table[start] == 0 && table[start + 1] == 0 {
        return Some((&[], start + 2));
    }

    let mut pos = start;
    while pos + 1 < table.len() {
        if table[pos] == 0 && table[pos + 1] == 0 {
            return Some((&table[start..=pos], pos + 2));
        }
        pos += 1;
    }
    None
}

/// Fetches the 1-based SMBIOS string index stored at `field_offset` in `formatted`.
fn get_string_opt(formatted: &[u8], field_offset: usize, strings: &[u8]) -> String {
    let Some(&idx) = formatted.get(field_offset) else {
        return String::new();
    };
    get_smbios_string(strings, idx)
}

/// Extracts and trims the 1-based NUL-terminated string `index` from `strings`.
fn get_smbios_string(strings: &[u8], index: u8) -> String {
    if index == 0 || strings.is_empty() {
        return String::new();
    }
    let target = (index - 1) as usize;
    for (i, raw) in strings.split(|&b| b == 0).enumerate() {
        if i == target {
            // Decode printable ASCII/UTF-8 bytes cleanly and trim BIOS padding whitespace.
            let text = match core::str::from_utf8(raw) {
                Ok(s) => s.trim().to_string(),
                Err(_) => {
                    let mut out = String::new();
                    for &b in raw {
                        if b.is_ascii_graphic() || b == b' ' {
                            out.push(b as char);
                        }
                    }
                    out.trim().to_string()
                }
            };
            return text;
        }
    }
    String::new()
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}
