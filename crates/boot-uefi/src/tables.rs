//! Firmware table discovery (ACPI 2.0/1.0 RSDP and SMBIOS 3.0/2.x EPS)
//! from `EFI_SYSTEM_TABLE.ConfigurationTable`.

use crate::serial_println;
use crate::uefi::{
    SystemTable, ACPI_10_TABLE_GUID, ACPI_20_TABLE_GUID, SMBIOS3_TABLE_GUID, SMBIOS_TABLE_GUID,
};

/// Discovered physical addresses of firmware descriptor tables.
#[derive(Debug, Clone, Copy, Default)]
pub struct FirmwareTables {
    pub acpi_rsdp_phys: u64,
    pub smbios_eps_phys: u64,
}

/// Scans `SystemTable.configuration_table` for ACPI RSDP and SMBIOS Entry Point tables.
///
/// Prefers ACPI 2.0+ over ACPI 1.0, and SMBIOS 3.0+ over SMBIOS 2.x.
pub unsafe fn discover_firmware_tables(st: &SystemTable) -> FirmwareTables {
    let mut acpi2_phys = 0u64;
    let mut acpi1_phys = 0u64;
    let mut smbios3_phys = 0u64;
    let mut smbios2_phys = 0u64;

    if st.configuration_table.is_null() || st.number_of_table_entries == 0 {
        serial_println!("[UEFI] Warning: UEFI ConfigurationTable is empty");
        return FirmwareTables::default();
    }

    let entries = core::slice::from_raw_parts(st.configuration_table, st.number_of_table_entries);
    for entry in entries {
        let addr = entry.vendor_table as u64;
        if addr == 0 {
            continue;
        }
        if entry.vendor_guid == ACPI_20_TABLE_GUID {
            acpi2_phys = addr;
        } else if entry.vendor_guid == ACPI_10_TABLE_GUID {
            acpi1_phys = addr;
        } else if entry.vendor_guid == SMBIOS3_TABLE_GUID {
            smbios3_phys = addr;
        } else if entry.vendor_guid == SMBIOS_TABLE_GUID {
            smbios2_phys = addr;
        }
    }

    let acpi_rsdp_phys = if acpi2_phys != 0 && validate_rsdp(acpi2_phys) {
        serial_println!("[UEFI] ACPI 2.0 RSDP found at {:#018x}", acpi2_phys);
        acpi2_phys
    } else if acpi1_phys != 0 && validate_rsdp(acpi1_phys) {
        serial_println!("[UEFI] ACPI 1.0 RSDP found at {:#018x}", acpi1_phys);
        acpi1_phys
    } else {
        serial_println!("[UEFI] Warning: ACPI RSDP not found in ConfigurationTable");
        0
    };

    let smbios_eps_phys = if smbios3_phys != 0 && validate_smbios3(smbios3_phys) {
        serial_println!("[UEFI] SMBIOS 3.0 EPS found at {:#018x}", smbios3_phys);
        smbios3_phys
    } else if smbios2_phys != 0 && validate_smbios2(smbios2_phys) {
        serial_println!("[UEFI] SMBIOS 2.x EPS found at {:#018x}", smbios2_phys);
        smbios2_phys
    } else {
        serial_println!("[UEFI] Info: SMBIOS Entry Point not found in ConfigurationTable");
        0
    };

    FirmwareTables {
        acpi_rsdp_phys,
        smbios_eps_phys,
    }
}

unsafe fn validate_rsdp(phys: u64) -> bool {
    let bytes = core::slice::from_raw_parts(phys as *const u8, 36);
    if &bytes[0..8] != b"RSD PTR " {
        return false;
    }
    // Validate ACPI 1.0 checksum (first 20 bytes must sum to 0 mod 256).
    let sum_v1: u8 = bytes[0..20].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    if sum_v1 != 0 {
        return false;
    }
    let revision = bytes[15];
    if revision >= 2 {
        let len = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
        if (36..=4096).contains(&len) {
            let ext = core::slice::from_raw_parts(phys as *const u8, len);
            let sum_v2: u8 = ext.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
            return sum_v2 == 0;
        }
    }
    true
}

unsafe fn validate_smbios3(phys: u64) -> bool {
    let bytes = core::slice::from_raw_parts(phys as *const u8, 24);
    if &bytes[0..5] != b"_SM3_" {
        return false;
    }
    let len = bytes[6] as usize;
    if (24..=256).contains(&len) {
        let eps = core::slice::from_raw_parts(phys as *const u8, len);
        let sum: u8 = eps.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        return sum == 0;
    }
    true
}

unsafe fn validate_smbios2(phys: u64) -> bool {
    let bytes = core::slice::from_raw_parts(phys as *const u8, 31);
    if &bytes[0..4] != b"_SM_" {
        return false;
    }
    let len = bytes[5] as usize;
    if (31..=256).contains(&len) {
        let eps = core::slice::from_raw_parts(phys as *const u8, len);
        let sum: u8 = eps.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        return sum == 0;
    }
    true
}
