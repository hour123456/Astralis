//! Checksum-verified ACPI RSDP and SMBIOS 2.1/3.0 entry point discovery for Legacy BIOS.

/// Scans a byte slice representing physical memory starting at `base_phys` on
/// 16-byte boundaries for a checksum-valid ACPI 1.0 or 2.0+ `"RSD PTR "` table.
pub fn find_acpi_rsdp_in_slice(mem: &[u8], base_phys: u64) -> Option<u64> {
    if mem.len() < 20 {
        return None;
    }

    let mut off = 0usize;
    while off + 20 <= mem.len() {
        if &mem[off..off + 8] == b"RSD PTR " && checksum_zero(&mem[off..off + 20]) {
            let revision = mem[off + 15];
            if revision == 0 {
                return Some(base_phys + off as u64);
            }
            // ACPI 2.0+ extended header includes length at offset 20..24.
            if off + 36 <= mem.len() {
                let len = u32::from_le_bytes([
                    mem[off + 20],
                    mem[off + 21],
                    mem[off + 22],
                    mem[off + 23],
                ]) as usize;
                if (36..=4096).contains(&len)
                    && off + len <= mem.len()
                    && checksum_zero(&mem[off..off + len])
                {
                    return Some(base_phys + off as u64);
                }
            }
        }
        off += 16;
    }

    None
}

/// Scans a byte slice representing physical memory starting at `base_phys` on
/// 16-byte boundaries for a checksum-valid SMBIOS 3.0 (`"_SM3_"`) or SMBIOS 2.1
/// (`"_SM_"`) Entry Point Structure. Prefers SMBIOS 3.0 if both exist.
pub fn find_smbios_eps_in_slice(mem: &[u8], base_phys: u64) -> Option<u64> {
    let mut fallback_v2: Option<u64> = None;
    let mut off = 0usize;

    while off + 24 <= mem.len() {
        // SMBIOS 3.0 (64-bit) Entry Point Structure ("_SM3_").
        if &mem[off..off + 5] == b"_SM3_" {
            let len = mem[off + 6] as usize;
            if (24..=64).contains(&len)
                && off + len <= mem.len()
                && checksum_zero(&mem[off..off + len])
            {
                return Some(base_phys + off as u64);
            }
        }

        // SMBIOS 2.1+ (32-bit) Entry Point Structure ("_SM_" + "_DMI_").
        if fallback_v2.is_none() && off + 0x1F <= mem.len() && &mem[off..off + 4] == b"_SM_" {
            let len = mem[off + 5] as usize;
            if (0x1F..=64).contains(&len)
                && off + len <= mem.len()
                && checksum_zero(&mem[off..off + len])
                && &mem[off + 0x10..off + 0x15] == b"_DMI_"
                && checksum_zero(&mem[off + 0x10..off + 0x1F])
            {
                fallback_v2 = Some(base_phys + off as u64);
            }
        }

        off += 16;
    }

    fallback_v2
}

/// Scans Legacy BIOS low memory (first 1 KiB of EBDA + `0xE0000..0xFFFFF`) for ACPI RSDP.
///
/// # Safety
/// Caller must ensure physical addresses `0x0000_0000 .. 0x0010_0000` are identity-mapped.
pub unsafe fn scan_acpi_rsdp() -> u64 {
    // BDA word at 0x040E holds the real-mode segment of the EBDA.
    let ebda_seg = core::ptr::read_volatile(0x040E as *const u16) as u64;
    let ebda_phys = ebda_seg << 4;
    if (0x0008_0000..=0x0009_FC00).contains(&ebda_phys) {
        let ebda = core::slice::from_raw_parts(ebda_phys as *const u8, 1024);
        if let Some(addr) = find_acpi_rsdp_in_slice(ebda, ebda_phys) {
            return addr;
        }
    }

    // Standard BIOS ROM area 0xE0000..0xFFFFF (128 KiB).
    let rom = core::slice::from_raw_parts(0x000E_0000 as *const u8, 0x20000);
    find_acpi_rsdp_in_slice(rom, 0x000E_0000).unwrap_or(0)
}

/// Scans Legacy BIOS ROM (`0xF0000..0xFFFFF`) for SMBIOS 3.0 or 2.1 Entry Point Structure.
///
/// # Safety
/// Caller must ensure physical addresses `0x000F_0000 .. 0x0010_0000` are identity-mapped.
pub unsafe fn scan_smbios_eps() -> u64 {
    let rom = core::slice::from_raw_parts(0x000F_0000 as *const u8, 0x10000);
    find_smbios_eps_in_slice(rom, 0x000F_0000).unwrap_or(0)
}

#[inline]
fn checksum_zero(bytes: &[u8]) -> bool {
    let mut sum = 0u8;
    for &b in bytes {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}
