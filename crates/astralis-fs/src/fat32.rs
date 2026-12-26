//! Full FAT32 Formatter and Read/Write Driver for the Astralis OS UEFI ESP (`/boot`).
//!
//! Features:
//! - Strictly FATGEN103 / UEFI OVMF / VMware UEFI compliant [`format_fat32`]
//!   (512-byte BPB, FSInfo at sector 1, Backup Boot Sector at sector 6, Backup FSInfo at sector 7,
//!   dual synchronized FAT copies, initialized Cluster 2 root directory).
//! - Full 8.3 short filename AND VFAT Long File Name (LFN, UTF-16LE including Korean/Unicode) support.
//! - Nested directory creation, file creation, overwrite, delete, and rename (including cross-dir move).
//! - **Dual BIOS+UEFI Boot Support**: [`Fat32Fs::write_file_contiguous`] allocates strictly contiguous
//!   clusters and returns the exact **partition-relative 512-byte LBA** so `aero-installer` and
//!   `astralis-updater` can patch `BiosBootHeader` for Legacy BIOS HDD boot while UEFI reads the
//!   exact same file through FAT32.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use astralis_abi::BlockDevice;

use crate::vfs::{
    normalize_path, path_components, split_parent_name, validate_entry_name, DirEntry, FileSystem,
    FsError, FsStats,
};

const SECTOR_SIZE: usize = 512;
const DIR_ENTRY_SIZE: usize = 32;
const FAT_ENTRIES_PER_SECTOR: u32 = 128;

const FAT32_MASK: u32 = 0x0FFF_FFFF;
const FAT32_FREE: u32 = 0x0000_0000;
const FAT32_BAD: u32 = 0x0FFF_FFF7;
const FAT32_EOC_MIN: u32 = 0x0FFF_FFF8;
const FAT32_EOC: u32 = 0x0FFF_FFFF;

const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_HIDDEN: u8 = 0x02;
const ATTR_SYSTEM: u8 = 0x04;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LONG_NAME: u8 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_VOLUME_ID;
const ATTR_LONG_NAME_MASK: u8 = ATTR_LONG_NAME | ATTR_DIRECTORY | ATTR_ARCHIVE;

const FSINFO_LEAD_SIG: u32 = 0x4161_5252;
const FSINFO_STRUC_SIG: u32 = 0x6141_7272;
const FSINFO_TRAIL_SIG: u32 = 0xAA55_0000;
const FSINFO_UNKNOWN: u32 = 0xFFFF_FFFF;

/// Microsoft FATGEN103 minimum cluster threshold for strict FAT32 classification
/// (required by UEFI OVMF `FatDxe`, VMware UEFI, Windows, and Linux).
pub const FAT32_MIN_SPEC_CLUSTERS: u32 = 65_525;

/// Parsed FAT32 BIOS Parameter Block (BPB) metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fat32Bpb {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u16,
    pub num_fats: u8,
    pub total_sectors: u32,
    pub fat_size_sectors: u32,
    pub root_cluster: u32,
    pub fs_info_sector: u16,
    pub backup_boot_sector: u16,
    pub volume_id: u32,
    pub volume_label: [u8; 11],
}

impl Fat32Bpb {
    /// First partition-relative 512-byte LBA of the Data Region (Cluster 2).
    pub const fn first_data_sector(&self) -> u64 {
        (self.reserved_sectors as u64) + (self.num_fats as u64) * (self.fat_size_sectors as u64)
    }

    /// Number of bytes in a single FAT32 cluster.
    pub const fn cluster_size_bytes(&self) -> usize {
        (self.bytes_per_sector as usize) * (self.sectors_per_cluster as usize)
    }

    /// Total number of allocatable data clusters (`clusters 2 .. 2 + cluster_count`).
    pub const fn cluster_count(&self) -> u32 {
        let data_secs = (self.total_sectors as u64).saturating_sub(self.first_data_sector());
        (data_secs / (self.sectors_per_cluster as u64)) as u32
    }

    /// Converts a valid cluster number (`>= 2`) to its partition-relative 512-byte LBA.
    pub const fn cluster_to_lba(&self, cluster: u32) -> u64 {
        self.first_data_sector() + ((cluster - 2) as u64) * (self.sectors_per_cluster as u64)
    }

    /// Returns the volume label trimmed of trailing spaces.
    pub fn label_str(&self) -> String {
        let s = core::str::from_utf8(&self.volume_label).unwrap_or("ASTRALIS");
        s.trim_end_matches(' ').to_string()
    }

    fn encode_boot_sector(&self) -> [u8; SECTOR_SIZE] {
        let mut s = [0u8; SECTOR_SIZE];
        // BS_jmpBoot (EB 58 90)
        s[0] = 0xEB;
        s[1] = 0x58;
        s[2] = 0x90;
        // BS_OEMName
        s[3..11].copy_from_slice(b"ASTRALIS");
        // BPB_BytsPerSec
        s[11..13].copy_from_slice(&self.bytes_per_sector.to_le_bytes());
        // BPB_SecPerClus
        s[13] = self.sectors_per_cluster;
        // BPB_RsvdSecCnt
        s[14..16].copy_from_slice(&self.reserved_sectors.to_le_bytes());
        // BPB_NumFATs
        s[16] = self.num_fats;
        // BPB_RootEntCnt = 0, BPB_TotSec16 = 0
        s[17..21].fill(0);
        // BPB_Media = fixed disk
        s[21] = 0xF8;
        // BPB_FATSz16 = 0
        s[22..24].fill(0);
        // BPB_SecPerTrk = 63, BPB_NumHeads = 255
        s[24..26].copy_from_slice(&63u16.to_le_bytes());
        s[26..28].copy_from_slice(&255u16.to_le_bytes());
        // BPB_HiddSec = 0
        s[28..32].fill(0);
        // BPB_TotSec32
        s[32..36].copy_from_slice(&self.total_sectors.to_le_bytes());
        // BPB_FATSz32
        s[36..40].copy_from_slice(&self.fat_size_sectors.to_le_bytes());
        // BPB_ExtFlags = 0 (mirroring active), BPB_FSVer = 0
        s[40..44].fill(0);
        // BPB_RootClus
        s[44..48].copy_from_slice(&self.root_cluster.to_le_bytes());
        // BPB_FSInfo
        s[48..50].copy_from_slice(&self.fs_info_sector.to_le_bytes());
        // BPB_BkBootSec
        s[50..52].copy_from_slice(&self.backup_boot_sector.to_le_bytes());
        // BPB_Reserved (12 bytes zero)
        s[52..64].fill(0);
        // BS_DrvNum = 0x80, BS_Reserved1 = 0, BS_BootSig = 0x29
        s[64] = 0x80;
        s[65] = 0x00;
        s[66] = 0x29;
        // BS_VolID
        s[67..71].copy_from_slice(&self.volume_id.to_le_bytes());
        // BS_VolLab
        s[71..82].copy_from_slice(&self.volume_label);
        // BS_FilSysType
        s[82..90].copy_from_slice(b"FAT32   ");
        // Boot sector signature 0x55AA
        s[510] = 0x55;
        s[511] = 0xAA;
        s
    }

    fn decode_boot_sector(s: &[u8; SECTOR_SIZE]) -> Result<Self, FsError> {
        if s[510] != 0x55 || s[511] != 0xAA {
            return Err(FsError::Corrupted("missing FAT32 0x55AA boot signature"));
        }
        let bytes_per_sector = u16::from_le_bytes(s[11..13].try_into().unwrap());
        let sectors_per_cluster = s[13];
        let reserved_sectors = u16::from_le_bytes(s[14..16].try_into().unwrap());
        let num_fats = s[16];
        let root_ent_cnt = u16::from_le_bytes(s[17..19].try_into().unwrap());
        let tot_sec_16 = u16::from_le_bytes(s[19..21].try_into().unwrap());
        let fat_sz_16 = u16::from_le_bytes(s[22..24].try_into().unwrap());
        let tot_sec_32 = u32::from_le_bytes(s[32..36].try_into().unwrap());
        let fat_size_sectors = u32::from_le_bytes(s[36..40].try_into().unwrap());
        let root_cluster = u32::from_le_bytes(s[44..48].try_into().unwrap());
        let fs_info_sector = u16::from_le_bytes(s[48..50].try_into().unwrap());
        let backup_boot_sector = u16::from_le_bytes(s[50..52].try_into().unwrap());
        let volume_id = u32::from_le_bytes(s[67..71].try_into().unwrap());
        let mut volume_label = [b' '; 11];
        volume_label.copy_from_slice(&s[71..82]);

        let total_sectors = if tot_sec_32 != 0 {
            tot_sec_32
        } else {
            tot_sec_16 as u32
        };

        if bytes_per_sector as usize != SECTOR_SIZE {
            return Err(FsError::Corrupted("FAT32 bytes_per_sector must be 512"));
        }
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Err(FsError::Corrupted("FAT32 sectors_per_cluster invalid"));
        }
        if reserved_sectors == 0 || num_fats == 0 {
            return Err(FsError::Corrupted("FAT32 reserved_sectors or num_fats is zero"));
        }
        if root_ent_cnt != 0 || fat_sz_16 != 0 || fat_size_sectors == 0 {
            return Err(FsError::Corrupted("volume is not FAT32"));
        }
        if root_cluster < 2 {
            return Err(FsError::Corrupted("FAT32 root_cluster < 2"));
        }

        let bpb = Self {
            bytes_per_sector,
            sectors_per_cluster,
            reserved_sectors,
            num_fats,
            total_sectors,
            fat_size_sectors,
            root_cluster,
            fs_info_sector,
            backup_boot_sector,
            volume_id,
            volume_label,
        };

        if bpb.first_data_sector() >= total_sectors as u64 || bpb.cluster_count() < 2 {
            return Err(FsError::Corrupted("FAT32 data region invalid"));
        }
        if bpb.root_cluster >= 2 + bpb.cluster_count() {
            return Err(FsError::Corrupted("FAT32 root_cluster out of range"));
        }

        Ok(bpb)
    }
}

fn encode_fsinfo(free_count: u32, next_free: u32) -> [u8; SECTOR_SIZE] {
    let mut s = [0u8; SECTOR_SIZE];
    s[0..4].copy_from_slice(&FSINFO_LEAD_SIG.to_le_bytes());
    s[484..488].copy_from_slice(&FSINFO_STRUC_SIG.to_le_bytes());
    s[488..492].copy_from_slice(&free_count.to_le_bytes());
    s[492..496].copy_from_slice(&next_free.to_le_bytes());
    s[508..512].copy_from_slice(&FSINFO_TRAIL_SIG.to_le_bytes());
    s
}

fn decode_fsinfo(s: &[u8; SECTOR_SIZE]) -> Option<(u32, u32)> {
    let lead = u32::from_le_bytes(s[0..4].try_into().unwrap());
    let struc = u32::from_le_bytes(s[484..488].try_into().unwrap());
    let trail = u32::from_le_bytes(s[508..512].try_into().unwrap());
    if lead == FSINFO_LEAD_SIG && struc == FSINFO_STRUC_SIG && trail == FSINFO_TRAIL_SIG {
        let free = u32::from_le_bytes(s[488..492].try_into().unwrap());
        let next = u32::from_le_bytes(s[492..496].try_into().unwrap());
        Some((free, next))
    } else {
        None
    }
}

fn div_ceil_u64(a: u64, b: u64) -> u64 {
    if a == 0 {
        0
    } else {
        (a - 1) / b + 1
    }
}

fn div_ceil_usize(a: usize, b: usize) -> usize {
    if a == 0 {
        0
    } else {
        (a - 1) / b + 1
    }
}

fn format_volume_label(label: &str) -> [u8; 11] {
    let mut out = [b' '; 11];
    let trimmed = label.trim();
    let src = if trimmed.is_empty() { "ASTRALIS" } else { trimmed };
    let mut idx = 0usize;
    for b in src.bytes() {
        if idx >= 11 {
            break;
        }
        let up = b.to_ascii_uppercase();
        if up.is_ascii_alphanumeric() || up == b' ' || up == b'_' || up == b'-' {
            out[idx] = up;
            idx += 1;
        }
    }
    if idx == 0 {
        out[..8].copy_from_slice(b"ASTRALIS");
    }
    out
}

fn compute_fat_size_sectors(total_sectors: u64, reserved: u64, num_fats: u64, spc: u64) -> u32 {
    let avail = total_sectors.saturating_sub(reserved);
    // Exact closed-form lower bound satisfying 128 * F >= 2 + (avail - num_fats * F) / spc.
    let numer = avail + 2 * spc;
    let denom = 128 * spc + num_fats;
    let mut fat_sz = div_ceil_u64(numer, denom).max(1);
    loop {
        let data_secs = avail.saturating_sub(num_fats * fat_sz);
        let clusters = data_secs / spc;
        if fat_sz * 128 >= clusters + 2 {
            return fat_sz as u32;
        }
        fat_sz += 1;
    }
}

/// Formats `dev` (512-byte sectors) as a strictly UEFI-compliant FAT32 filesystem.
///
/// Writes:
/// - Sector 0: FAT32 Boot Sector / BPB with `0x55AA` signature
/// - Sector 1: Valid FSInfo sector (`RRaA` / `rrAa` / `0xAA550000`)
/// - Sector 6: Exact Backup Boot Sector
/// - Sector 7: Exact Backup FSInfo Sector
/// - Two synchronized FAT tables initialized with clusters 0, 1, and 2 (Root EOC)
/// - Zeroed Cluster 2 Root Directory with Volume Label entry
///
/// For any partition `>= 34 MiB` (all real UEFI ESPs), cluster geometry automatically
/// guarantees `>= 65,525` data clusters per Microsoft FATGEN103.
pub fn format_fat32<D: BlockDevice>(dev: &mut D, label: &str) -> Result<Fat32Bpb, FsError> {
    if dev.is_read_only() {
        return Err(FsError::ReadOnly);
    }
    if dev.sector_size() != SECTOR_SIZE {
        return Err(FsError::NotSupported);
    }
    let total_sectors_u64 = dev.sector_count();
    if total_sectors_u64 < 128 || total_sectors_u64 > u32::MAX as u64 {
        return Err(FsError::NoSpace);
    }

    let reserved_sectors: u16 = 32;
    let num_fats: u8 = 2;

    // Pick initial sectors_per_cluster based on partition size, then shrink if needed
    // to achieve >= 65,525 clusters (strict FATGEN103 FAT32 threshold).
    let mut spc: u8 = if total_sectors_u64 < 262_144 {
        1 // < 128 MiB -> 512B cluster
    } else if total_sectors_u64 < 524_288 {
        2 // 128..256 MiB -> 1 KiB cluster
    } else if total_sectors_u64 < 1_048_576 {
        4 // 256..512 MiB -> 2 KiB cluster
    } else if total_sectors_u64 < 16_777_216 {
        8 // 512 MiB..8 GiB -> 4 KiB cluster
    } else if total_sectors_u64 < 33_554_432 {
        16
    } else if total_sectors_u64 < 67_108_864 {
        32
    } else {
        64
    };

    let fat_size_sectors = loop {
        let fsz = compute_fat_size_sectors(
            total_sectors_u64,
            reserved_sectors as u64,
            num_fats as u64,
            spc as u64,
        );
        let data_secs = total_sectors_u64
            .saturating_sub(reserved_sectors as u64 + (num_fats as u64) * (fsz as u64));
        let clusters = data_secs / (spc as u64);
        if clusters >= FAT32_MIN_SPEC_CLUSTERS as u64 || spc == 1 {
            break fsz;
        }
        spc /= 2;
    };

    let volume_label = format_volume_label(label);
    let volume_id = crate::crc32::crc32(&volume_label) ^ 0x4153_5452;

    let bpb = Fat32Bpb {
        bytes_per_sector: SECTOR_SIZE as u16,
        sectors_per_cluster: spc,
        reserved_sectors,
        num_fats,
        total_sectors: total_sectors_u64 as u32,
        fat_size_sectors,
        root_cluster: 2,
        fs_info_sector: 1,
        backup_boot_sector: 6,
        volume_id,
        volume_label,
    };

    let cluster_count = bpb.cluster_count();
    if cluster_count < 4 {
        return Err(FsError::NoSpace);
    }

    let boot_sec = bpb.encode_boot_sector();
    let fsinfo_sec = encode_fsinfo(cluster_count.saturating_sub(1), 3);
    let zero_sec = [0u8; SECTOR_SIZE];

    // Write reserved sectors [0 .. 32).
    for lba in 0..(reserved_sectors as u64) {
        match lba {
            0 | 6 => dev.write_sectors(lba, &boot_sec)?,
            1 | 7 => dev.write_sectors(lba, &fsinfo_sec)?,
            _ => dev.write_sectors(lba, &zero_sec)?,
        }
    }

    // Zero both FAT tables in fast 64-sector batches.
    let zero_chunk = vec![0u8; 64 * SECTOR_SIZE];
    let total_fat_sectors = (num_fats as u64) * (fat_size_sectors as u64);
    let fat_base = reserved_sectors as u64;
    let mut written = 0u64;
    while written < total_fat_sectors {
        let batch = (total_fat_sectors - written).min(64);
        dev.write_sectors(
            fat_base + written,
            &zero_chunk[..(batch as usize) * SECTOR_SIZE],
        )?;
        written += batch;
    }

    // Initialize FAT[0], FAT[1], FAT[2] in both FAT copies.
    let mut first_fat_sec = [0u8; SECTOR_SIZE];
    first_fat_sec[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
    first_fat_sec[4..8].copy_from_slice(&FAT32_EOC.to_le_bytes());
    first_fat_sec[8..12].copy_from_slice(&FAT32_EOC.to_le_bytes());
    for copy in 0..(num_fats as u64) {
        let lba = fat_base + copy * (fat_size_sectors as u64);
        dev.write_sectors(lba, &first_fat_sec)?;
    }

    // Zero Root Directory Cluster (Cluster 2) and place Volume Label entry at slot 0.
    let mut root_cluster_buf = vec![0u8; bpb.cluster_size_bytes()];
    root_cluster_buf[0..11].copy_from_slice(&bpb.volume_label);
    root_cluster_buf[11] = ATTR_VOLUME_ID;
    dev.write_sectors(bpb.cluster_to_lba(bpb.root_cluster), &root_cluster_buf)?;

    dev.flush()?;
    Ok(bpb)
}

fn sfn_checksum(sfn: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &b in sfn {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn is_valid_83_char(b: u8) -> bool {
    matches!(
        b,
        b'A'..=b'Z'
            | b'0'..=b'9'
            | b'!'
            | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'-'
            | b'@'
            | b'^'
            | b'_'
            | b'`'
            | b'{'
            | b'}'
            | b'~'
    )
}

/// Checks if `name` can be stored as a single exact uppercase 8.3 SFN without LFN entries.
fn try_exact_83(name: &str) -> Option<[u8; 11]> {
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') || !name.is_ascii() {
        return None;
    }
    let bytes = name.as_bytes();
    let mut dot_pos = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'.' {
            if dot_pos.is_some() {
                return None;
            }
            dot_pos = Some(i);
        } else if !is_valid_83_char(b) {
            return None;
        }
    }

    let (base, ext) = match dot_pos {
        Some(pos) => (&bytes[..pos], &bytes[pos + 1..]),
        None => (bytes, &[][..]),
    };

    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }
    if dot_pos.is_some() && ext.is_empty() {
        return None;
    }

    let mut sfn = [b' '; 11];
    sfn[..base.len()].copy_from_slice(base);
    sfn[8..8 + ext.len()].copy_from_slice(ext);
    Some(sfn)
}

/// Generates a unique valid 8.3 short alias (`BASENA~1.EXT`) avoiding collisions with `existing_sfns`.
fn generate_short_alias(name: &str, existing_sfns: &[[u8; 11]]) -> [u8; 11] {
    let trimmed = name.trim_matches(|c| c == ' ' || c == '.');
    let (raw_base, raw_ext) = match trimmed.rfind('.') {
        Some(pos) if pos > 0 => (&trimmed[..pos], &trimmed[pos + 1..]),
        _ => (trimmed, ""),
    };

    let sanitize = |s: &str, max_len: usize| -> Vec<u8> {
        let mut out = Vec::new();
        for ch in s.chars() {
            if out.len() >= max_len {
                break;
            }
            if ch == ' ' || ch == '.' {
                continue;
            }
            if ch.is_ascii() {
                let up = (ch as u8).to_ascii_uppercase();
                out.push(if is_valid_83_char(up) { up } else { b'_' });
            } else {
                out.push(b'_');
            }
        }
        out
    };

    let mut base = sanitize(raw_base, 8);
    if base.is_empty() {
        base.extend_from_slice(b"FILE");
    }
    let ext = sanitize(raw_ext, 3);

    for n in 1u32..=999_999 {
        let suffix = alloc::format!("~{}", n);
        let suf_bytes = suffix.as_bytes();
        let prefix_len = base.len().min(8usize.saturating_sub(suf_bytes.len()));
        let mut sfn = [b' '; 11];
        sfn[..prefix_len].copy_from_slice(&base[..prefix_len]);
        sfn[prefix_len..prefix_len + suf_bytes.len()].copy_from_slice(suf_bytes);
        sfn[8..8 + ext.len()].copy_from_slice(&ext);
        if !existing_sfns.contains(&sfn) {
            return sfn;
        }
    }

    // Fallback (unreachable in practice).
    let mut sfn = *b"FILE_000   ";
    sfn[8..8 + ext.len()].copy_from_slice(&ext);
    sfn
}

fn decode_sfn(raw: &[u8; 11], nt_res: u8) -> String {
    let mut first_byte = raw[0];
    if first_byte == 0x05 {
        first_byte = 0xE5;
    }
    let mut base_bytes = [0u8; 8];
    base_bytes[0] = first_byte;
    base_bytes[1..8].copy_from_slice(&raw[1..8]);

    let base_len = base_bytes
        .iter()
        .rposition(|&b| b != b' ')
        .map(|p| p + 1)
        .unwrap_or(0);
    let ext_len = raw[8..11]
        .iter()
        .rposition(|&b| b != b' ')
        .map(|p| p + 1)
        .unwrap_or(0);

    let lower_base = (nt_res & 0x08) != 0;
    let lower_ext = (nt_res & 0x10) != 0;

    let mut out = String::with_capacity(base_len + ext_len + 1);
    for &b in &base_bytes[..base_len] {
        let c = if lower_base {
            b.to_ascii_lowercase()
        } else {
            b
        };
        out.push(c as char);
    }
    if ext_len > 0 {
        out.push('.');
        for &b in &raw[8..8 + ext_len] {
            let c = if lower_ext {
                b.to_ascii_lowercase()
            } else {
                b
            };
            out.push(c as char);
        }
    }
    out
}

fn extract_lfn_chunk(entry: &[u8]) -> [u16; 13] {
    let mut chars = [0u16; 13];
    for i in 0..5 {
        let off = 1 + i * 2;
        chars[i] = u16::from_le_bytes([entry[off], entry[off + 1]]);
    }
    for i in 0..6 {
        let off = 14 + i * 2;
        chars[5 + i] = u16::from_le_bytes([entry[off], entry[off + 1]]);
    }
    for i in 0..2 {
        let off = 28 + i * 2;
        chars[11 + i] = u16::from_le_bytes([entry[off], entry[off + 1]]);
    }
    chars
}

fn build_lfn_entries(name: &str, sfn: &[u8; 11]) -> Vec<[u8; DIR_ENTRY_SIZE]> {
    let utf16: Vec<u16> = name.encode_utf16().collect();
    let count = div_ceil_usize(utf16.len(), 13).max(1);
    let checksum = sfn_checksum(sfn);
    let mut entries = Vec::with_capacity(count);

    // Emit in reverse order on disk: highest seq (OR 0x40) first, down to 1.
    for rev in (0..count).rev() {
        let mut entry = [0u8; DIR_ENTRY_SIZE];
        let mut ord = (rev + 1) as u8;
        if rev + 1 == count {
            ord |= 0x40;
        }
        entry[0] = ord;
        entry[11] = ATTR_LONG_NAME;
        entry[12] = 0x00;
        entry[13] = checksum;
        entry[26] = 0x00;
        entry[27] = 0x00;

        let base_idx = rev * 13;
        let mut slots = [0xFFFFu16; 13];
        for i in 0..13 {
            let idx = base_idx + i;
            if idx < utf16.len() {
                slots[i] = utf16[idx];
            } else if idx == utf16.len() {
                slots[i] = 0x0000;
            } else {
                slots[i] = 0xFFFF;
            }
        }

        for i in 0..5 {
            let off = 1 + i * 2;
            entry[off..off + 2].copy_from_slice(&slots[i].to_le_bytes());
        }
        for i in 0..6 {
            let off = 14 + i * 2;
            entry[off..off + 2].copy_from_slice(&slots[5 + i].to_le_bytes());
        }
        for i in 0..2 {
            let off = 28 + i * 2;
            entry[off..off + 2].copy_from_slice(&slots[11 + i].to_le_bytes());
        }
        entries.push(entry);
    }

    entries
}

fn fat_names_equal(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn decode_fat_timestamp(date: u16, time: u16) -> u64 {
    if date == 0 && time == 0 {
        return 0;
    }
    let year = 1980u64 + ((date >> 9) & 0x7F) as u64;
    let month = ((date >> 5) & 0x0F).clamp(1, 12) as u64;
    let day = (date & 0x1F).clamp(1, 31) as u64;
    let hour = ((time >> 11) & 0x1F).min(23) as u64;
    let min = ((time >> 5) & 0x3F).min(59) as u64;
    let sec = ((time & 0x1F) * 2).min(59) as u64;
    // Approximate epoch seconds (good enough for metadata timestamps in no_std).
    let days_since_1970 = (year.saturating_sub(1970)) * 365
        + (year.saturating_sub(1969)) / 4
        + (month - 1) * 30
        + (day - 1);
    days_since_1970 * 86_400 + hour * 3_600 + min * 60 + sec
}

fn default_fat_date_time() -> (u16, u16) {
    // 2026-01-01 00:00:00
    let date: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;
    let time: u16 = 0;
    (date, time)
}

#[derive(Debug, Clone)]
struct ParsedFatEntry {
    name: String,
    sfn: [u8; 11],
    attr: u8,
    first_cluster: u32,
    file_size: u32,
    modified_ts: u64,
    /// First directory slot index (inclusive, starts at first LFN slot if LFN is present).
    first_slot: usize,
    /// Slot index of the 8.3 SFN entry itself.
    sfn_slot: usize,
}

impl ParsedFatEntry {
    fn is_dir(&self) -> bool {
        (self.attr & ATTR_DIRECTORY) != 0
    }
}

/// Mounted FAT32 filesystem driver supporting full R/W, VFAT LFN, and contiguous LBA allocation.
pub struct Fat32Fs<D: BlockDevice> {
    dev: D,
    bpb: Fat32Bpb,
    free_count: u32,
    next_free: u32,
}

impl<D: BlockDevice> Fat32Fs<D> {
    /// Formats `dev` as FAT32 and immediately mounts it.
    pub fn format(mut dev: D, label: &str) -> Result<Self, FsError> {
        let _ = format_fat32(&mut dev, label)?;
        Self::mount(dev)
    }

    /// Mounts an existing FAT32 filesystem from `dev`.
    pub fn mount(mut dev: D) -> Result<Self, FsError> {
        if dev.sector_size() != SECTOR_SIZE {
            return Err(FsError::NotSupported);
        }
        let mut sec0 = [0u8; SECTOR_SIZE];
        dev.read_sectors(0, &mut sec0)?;
        let bpb = match Fat32Bpb::decode_boot_sector(&sec0) {
            Ok(bpb) => bpb,
            Err(err) => {
                // Fallback to backup boot sector 6 if primary sector 0 is corrupted.
                let mut sec6 = [0u8; SECTOR_SIZE];
                if dev.sector_count() > 6 && dev.read_sectors(6, &mut sec6).is_ok() {
                    Fat32Bpb::decode_boot_sector(&sec6)?
                } else {
                    return Err(err);
                }
            }
        };

        if (bpb.total_sectors as u64) > dev.sector_count() {
            return Err(FsError::Corrupted(
                "FAT32 BPB total_sectors exceeds block device size",
            ));
        }

        let mut free_count = FSINFO_UNKNOWN;
        let mut next_free = 3u32;
        if bpb.fs_info_sector > 0 && bpb.fs_info_sector < bpb.reserved_sectors {
            let mut fsi = [0u8; SECTOR_SIZE];
            if dev.read_sectors(bpb.fs_info_sector as u64, &mut fsi).is_ok() {
                if let Some((fc, nf)) = decode_fsinfo(&fsi) {
                    free_count = fc;
                    if nf >= 2 && nf < 2 + bpb.cluster_count() {
                        next_free = nf;
                    }
                }
            }
        }

        let mut fs = Self {
            dev,
            bpb,
            free_count,
            next_free,
        };

        if fs.free_count == FSINFO_UNKNOWN || fs.free_count > fs.bpb.cluster_count() {
            fs.free_count = fs.count_free_clusters()?;
        }

        Ok(fs)
    }

    /// Returns the parsed BPB metadata.
    pub fn bpb(&self) -> &Fat32Bpb {
        &self.bpb
    }

    /// Consumes the driver and returns the underlying block device.
    pub fn into_device(mut self) -> D {
        let _ = self.flush_fsinfo();
        let _ = self.dev.flush();
        self.dev
    }

    /// Borrows the underlying block device immutably.
    pub fn device(&self) -> &D {
        &self.dev
    }

    /// Returns the partition-relative starting 512-byte LBA of the file at `path`,
    /// or `None` if not found, if `path` is a directory, or if the file is empty (0 clusters).
    pub fn file_first_lba(&mut self, path: &str) -> Option<u64> {
        let entry = self.resolve_entry(path).ok().flatten()?;
        if entry.is_dir() || entry.first_cluster < 2 {
            return None;
        }
        Some(self.bpb.cluster_to_lba(entry.first_cluster))
    }

    /// Returns `true` if all clusters belonging to `path` are strictly contiguous on disk.
    pub fn is_file_contiguous(&mut self, path: &str) -> Result<bool, FsError> {
        let entry = self.resolve_entry(path)?.ok_or(FsError::NotFound)?;
        if entry.is_dir() {
            return Err(FsError::IsADirectory);
        }
        if entry.first_cluster < 2 {
            return Ok(true);
        }
        let chain = self.read_cluster_chain(entry.first_cluster)?;
        for win in chain.windows(2) {
            if win[1] != win[0] + 1 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Writes `data` to `path` using **strictly contiguous clusters** in FAT32 and returns
    /// the file's **partition-relative starting 512-byte LBA**.
    ///
    /// This enables dual BIOS+UEFI boot: UEFI firmware reads the file through FAT32, while
    /// Legacy BIOS `bios_stage.bin` reads the exact same contiguous sectors directly via INT 13h.
    pub fn write_file_contiguous(&mut self, path: &str, data: &[u8]) -> Result<u64, FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        let parent_cluster = self.resolve_dir_cluster(&parent_path)?;

        let existing = self.find_in_dir(parent_cluster, &name)?;
        if let Some(ref e) = existing {
            if e.is_dir() {
                return Err(FsError::IsADirectory);
            }
        }

        let cluster_bytes = self.bpb.cluster_size_bytes();
        let clusters_needed = div_ceil_usize(data.len(), cluster_bytes) as u32;

        if clusters_needed == 0 {
            // Empty file: free old chain and set first_cluster = 0.
            if let Some(ref e) = existing {
                if e.first_cluster >= 2 {
                    self.free_cluster_chain(e.first_cluster)?;
                }
                self.update_sfn_entry(parent_cluster, e.sfn_slot, 0, 0)?;
            } else {
                self.insert_dir_entry(parent_cluster, &name, ATTR_ARCHIVE, 0, 0)?;
            }
            self.flush_fsinfo()?;
            self.dev.flush()?;
            return Ok(0);
        }

        // First search strictly free clusters without disturbing the existing file's clusters.
        let mut reused_old_chain = false;
        let start_cluster = match self.find_contiguous_free_run(clusters_needed, None)? {
            Some(start) => start,
            None => {
                // Retry allowing reuse of the existing file's own cluster chain.
                if let Some(ref e) = existing {
                    if e.first_cluster >= 2 {
                        let old_chain = self.read_cluster_chain(e.first_cluster)?;
                        if let Some(start) =
                            self.find_contiguous_free_run(clusters_needed, Some(&old_chain))?
                        {
                            self.free_cluster_chain(e.first_cluster)?;
                            reused_old_chain = true;
                            start
                        } else {
                            return Err(FsError::NoSpace);
                        }
                    } else {
                        return Err(FsError::NoSpace);
                    }
                } else {
                    return Err(FsError::NoSpace);
                }
            }
        };

        let first_lba = self.bpb.cluster_to_lba(start_cluster);

        // Write contiguous payload sectors (zero-padding tail of final cluster).
        let total_cluster_bytes = (clusters_needed as usize) * cluster_bytes;
        let mut padded = vec![0u8; total_cluster_bytes];
        padded[..data.len()].copy_from_slice(data);
        self.dev.write_sectors(first_lba, &padded)?;

        // Commit contiguous FAT chain across all FAT copies.
        self.write_contiguous_fat_chain(start_cluster, clusters_needed)?;

        // Create or update the directory entry.
        let file_size = u32::try_from(data.len()).map_err(|_| FsError::NoSpace)?;
        if let Some(ref e) = existing {
            self.update_sfn_entry(parent_cluster, e.sfn_slot, start_cluster, file_size)?;
            if !reused_old_chain && e.first_cluster >= 2 {
                self.free_cluster_chain(e.first_cluster)?;
            }
        } else {
            self.insert_dir_entry(
                parent_cluster,
                &name,
                ATTR_ARCHIVE,
                start_cluster,
                file_size,
            )?;
        }

        self.flush_fsinfo()?;
        self.dev.flush()?;
        Ok(first_lba)
    }

    // ------------------------------------------------------------------------
    // Low-level FAT table & cluster helpers
    // ------------------------------------------------------------------------

    fn max_cluster(&self) -> u32 {
        2 + self.bpb.cluster_count()
    }

    fn read_fat_entry(&mut self, cluster: u32) -> Result<u32, FsError> {
        if cluster < 2 || cluster >= self.max_cluster() {
            return Err(FsError::Corrupted("FAT32 cluster index out of range"));
        }
        let fat_sector = (self.bpb.reserved_sectors as u64) + (cluster / FAT_ENTRIES_PER_SECTOR) as u64;
        let off = ((cluster % FAT_ENTRIES_PER_SECTOR) as usize) * 4;
        let mut buf = [0u8; SECTOR_SIZE];
        self.dev.read_sectors(fat_sector, &mut buf)?;
        Ok(u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) & FAT32_MASK)
    }

    fn write_fat_entry(&mut self, cluster: u32, value: u32) -> Result<(), FsError> {
        if cluster < 2 || cluster >= self.max_cluster() {
            return Err(FsError::Corrupted("FAT32 cluster index out of range"));
        }
        let rel_sector = (cluster / FAT_ENTRIES_PER_SECTOR) as u64;
        let off = ((cluster % FAT_ENTRIES_PER_SECTOR) as usize) * 4;
        let mut buf = [0u8; SECTOR_SIZE];
        self.dev
            .read_sectors(self.bpb.reserved_sectors as u64 + rel_sector, &mut buf)?;
        let old = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        let new_val = (old & !FAT32_MASK) | (value & FAT32_MASK);
        buf[off..off + 4].copy_from_slice(&new_val.to_le_bytes());

        for copy in 0..(self.bpb.num_fats as u64) {
            let lba = (self.bpb.reserved_sectors as u64)
                + copy * (self.bpb.fat_size_sectors as u64)
                + rel_sector;
            self.dev.write_sectors(lba, &buf)?;
        }
        Ok(())
    }

    /// Writes a strictly contiguous FAT chain `[start .. start + count)` in batched sector writes
    /// across all FAT copies and updates `free_count` / `next_free`.
    fn write_contiguous_fat_chain(&mut self, start: u32, count: u32) -> Result<(), FsError> {
        if count == 0 {
            return Ok(());
        }
        let end = start
            .checked_add(count)
            .ok_or(FsError::Corrupted("cluster overflow"))?;
        if start < 2 || end > self.max_cluster() {
            return Err(FsError::Corrupted("contiguous cluster range out of bounds"));
        }

        let first_fat_sec = start / FAT_ENTRIES_PER_SECTOR;
        let last_fat_sec = (end - 1) / FAT_ENTRIES_PER_SECTOR;
        let num_secs = (last_fat_sec - first_fat_sec + 1) as usize;
        let mut fat_buf = vec![0u8; num_secs * SECTOR_SIZE];
        self.dev.read_sectors(
            self.bpb.reserved_sectors as u64 + first_fat_sec as u64,
            &mut fat_buf,
        )?;

        for i in 0..count {
            let clus = start + i;
            let next = if i + 1 < count { clus + 1 } else { FAT32_EOC };
            let entry_idx = (clus - first_fat_sec * FAT_ENTRIES_PER_SECTOR) as usize;
            let off = entry_idx * 4;
            let old = u32::from_le_bytes(fat_buf[off..off + 4].try_into().unwrap());
            let new_val = (old & !FAT32_MASK) | (next & FAT32_MASK);
            fat_buf[off..off + 4].copy_from_slice(&new_val.to_le_bytes());
        }

        for copy in 0..(self.bpb.num_fats as u64) {
            let lba = (self.bpb.reserved_sectors as u64)
                + copy * (self.bpb.fat_size_sectors as u64)
                + first_fat_sec as u64;
            self.dev.write_sectors(lba, &fat_buf)?;
        }

        self.free_count = self.free_count.saturating_sub(count);
        self.next_free = if end < self.max_cluster() { end } else { 2 };
        Ok(())
    }

    fn count_free_clusters(&mut self) -> Result<u32, FsError> {
        let max_c = self.max_cluster();
        let mut free = 0u32;
        let mut sec_buf = [0u8; SECTOR_SIZE];
        let mut sec_idx = 0u32;
        while sec_idx < self.bpb.fat_size_sectors {
            self.dev
                .read_sectors(self.bpb.reserved_sectors as u64 + sec_idx as u64, &mut sec_buf)?;
            let base_c = sec_idx * FAT_ENTRIES_PER_SECTOR;
            for i in 0..FAT_ENTRIES_PER_SECTOR {
                let c = base_c + i;
                if c < 2 {
                    continue;
                }
                if c >= max_c {
                    return Ok(free);
                }
                let off = (i as usize) * 4;
                let val = u32::from_le_bytes(sec_buf[off..off + 4].try_into().unwrap()) & FAT32_MASK;
                if val == FAT32_FREE {
                    free += 1;
                }
            }
            sec_idx += 1;
        }
        Ok(free)
    }

    fn find_contiguous_free_run(
        &mut self,
        needed: u32,
        treat_as_free: Option<&[u32]>,
    ) -> Result<Option<u32>, FsError> {
        if needed == 0 {
            return Ok(Some(2));
        }
        let max_c = self.max_cluster();
        if needed > self.bpb.cluster_count() {
            return Ok(None);
        }

        let mut run_start = 2u32;
        let mut run_len = 0u32;
        let mut sec_buf = [0u8; SECTOR_SIZE];
        let mut sec_idx = 0u32;
        while sec_idx < self.bpb.fat_size_sectors {
            self.dev
                .read_sectors(self.bpb.reserved_sectors as u64 + sec_idx as u64, &mut sec_buf)?;
            let base_c = sec_idx * FAT_ENTRIES_PER_SECTOR;
            for i in 0..FAT_ENTRIES_PER_SECTOR {
                let c = base_c + i;
                if c < 2 {
                    continue;
                }
                if c >= max_c {
                    return Ok(None);
                }
                let off = (i as usize) * 4;
                let val = u32::from_le_bytes(sec_buf[off..off + 4].try_into().unwrap()) & FAT32_MASK;
                let is_free = val == FAT32_FREE
                    || treat_as_free.map(|set| set.contains(&c)).unwrap_or(false);
                if is_free {
                    if run_len == 0 {
                        run_start = c;
                    }
                    run_len += 1;
                    if run_len == needed {
                        return Ok(Some(run_start));
                    }
                } else {
                    run_len = 0;
                }
            }
            sec_idx += 1;
        }
        Ok(None)
    }

    fn alloc_clusters(&mut self, count: u32) -> Result<Vec<u32>, FsError> {
        if count == 0 {
            return Ok(Vec::new());
        }
        // Prefer a contiguous run when available.
        if let Some(start) = self.find_contiguous_free_run(count, None)? {
            self.write_contiguous_fat_chain(start, count)?;
            return Ok((start..start + count).collect());
        }

        // Fall back to fragmented allocation if disk is fragmented.
        let max_c = self.max_cluster();
        let mut allocated = Vec::with_capacity(count as usize);
        let mut sec_buf = [0u8; SECTOR_SIZE];

        let scan_start_sec = self.next_free.max(2) / FAT_ENTRIES_PER_SECTOR;
        for pass in 0..2 {
            let (from_sec, to_sec) = if pass == 0 {
                (scan_start_sec, self.bpb.fat_size_sectors)
            } else {
                (0, scan_start_sec)
            };
            for sec_idx in from_sec..to_sec {
                self.dev.read_sectors(
                    self.bpb.reserved_sectors as u64 + sec_idx as u64,
                    &mut sec_buf,
                )?;
                let base_c = sec_idx * FAT_ENTRIES_PER_SECTOR;
                for i in 0..FAT_ENTRIES_PER_SECTOR {
                    let c = base_c + i;
                    if c < 2 || c >= max_c {
                        continue;
                    }
                    let off = (i as usize) * 4;
                    let val =
                        u32::from_le_bytes(sec_buf[off..off + 4].try_into().unwrap()) & FAT32_MASK;
                    if val == FAT32_FREE {
                        allocated.push(c);
                        if allocated.len() == count as usize {
                            break;
                        }
                    }
                }
                if allocated.len() == count as usize {
                    break;
                }
            }
            if allocated.len() == count as usize {
                break;
            }
        }

        if allocated.len() < count as usize {
            return Err(FsError::NoSpace);
        }

        for i in 0..allocated.len() {
            let next = if i + 1 < allocated.len() {
                allocated[i + 1]
            } else {
                FAT32_EOC
            };
            self.write_fat_entry(allocated[i], next)?;
        }
        self.free_count = self.free_count.saturating_sub(count);
        if let Some(&last) = allocated.last() {
            self.next_free = if last + 1 < max_c { last + 1 } else { 2 };
        }
        Ok(allocated)
    }

    fn free_cluster_chain(&mut self, first_cluster: u32) -> Result<(), FsError> {
        if first_cluster < 2 {
            return Ok(());
        }
        let chain = self.read_cluster_chain(first_cluster)?;
        for &c in &chain {
            self.write_fat_entry(c, FAT32_FREE)?;
            self.free_count = self
                .free_count
                .saturating_add(1)
                .min(self.bpb.cluster_count());
            if c < self.next_free {
                self.next_free = c;
            }
        }
        Ok(())
    }

    fn read_cluster_chain(&mut self, first_cluster: u32) -> Result<Vec<u32>, FsError> {
        if first_cluster < 2 || first_cluster >= self.max_cluster() {
            return Err(FsError::Corrupted("invalid FAT32 starting cluster"));
        }
        let mut chain = Vec::new();
        let mut cur = first_cluster;
        let max_len = self.bpb.cluster_count() as usize;
        while chain.len() <= max_len {
            chain.push(cur);
            let next = self.read_fat_entry(cur)?;
            if next >= FAT32_EOC_MIN {
                return Ok(chain);
            }
            if next == FAT32_FREE || next == FAT32_BAD || next < 2 || next >= self.max_cluster() {
                return Err(FsError::Corrupted("broken FAT32 cluster chain"));
            }
            cur = next;
        }
        Err(FsError::Corrupted("cyclic FAT32 cluster chain"))
    }

    fn read_cluster(&mut self, cluster: u32, buf: &mut [u8]) -> Result<(), FsError> {
        let lba = self.bpb.cluster_to_lba(cluster);
        self.dev.read_sectors(lba, buf)?;
        Ok(())
    }

    fn write_cluster(&mut self, cluster: u32, buf: &[u8]) -> Result<(), FsError> {
        let lba = self.bpb.cluster_to_lba(cluster);
        self.dev.write_sectors(lba, buf)?;
        Ok(())
    }

    fn flush_fsinfo(&mut self) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Ok(());
        }
        if self.bpb.fs_info_sector > 0 && self.bpb.fs_info_sector < self.bpb.reserved_sectors {
            let fsi = encode_fsinfo(self.free_count, self.next_free);
            self.dev
                .write_sectors(self.bpb.fs_info_sector as u64, &fsi)?;
            if self.bpb.backup_boot_sector > 0
                && (self.bpb.backup_boot_sector + 1) < self.bpb.reserved_sectors
            {
                self.dev
                    .write_sectors((self.bpb.backup_boot_sector + 1) as u64, &fsi)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------------
    // Directory reading & manipulation (8.3 + VFAT LFN)
    // ------------------------------------------------------------------------

    fn read_dir_raw_bytes(&mut self, dir_cluster: u32) -> Result<(Vec<u32>, Vec<u8>), FsError> {
        let chain = self.read_cluster_chain(dir_cluster)?;
        let csize = self.bpb.cluster_size_bytes();
        let mut data = vec![0u8; chain.len() * csize];
        for (i, &c) in chain.iter().enumerate() {
            self.read_cluster(c, &mut data[i * csize..(i + 1) * csize])?;
        }
        Ok((chain, data))
    }

    fn write_dir_slot(&mut self, chain: &[u32], slot: usize, raw: &[u8; DIR_ENTRY_SIZE]) -> Result<(), FsError> {
        let csize = self.bpb.cluster_size_bytes();
        let slots_per_cluster = csize / DIR_ENTRY_SIZE;
        let cluster_idx = slot / slots_per_cluster;
        let slot_in_cluster = slot % slots_per_cluster;
        let cluster = *chain
            .get(cluster_idx)
            .ok_or(FsError::Corrupted("directory slot cluster out of range"))?;

        let byte_off = slot_in_cluster * DIR_ENTRY_SIZE;
        let sector_in_cluster = byte_off / SECTOR_SIZE;
        let off_in_sector = byte_off % SECTOR_SIZE;
        let lba = self.bpb.cluster_to_lba(cluster) + sector_in_cluster as u64;

        let mut sec = [0u8; SECTOR_SIZE];
        self.dev.read_sectors(lba, &mut sec)?;
        sec[off_in_sector..off_in_sector + DIR_ENTRY_SIZE].copy_from_slice(raw);
        self.dev.write_sectors(lba, &sec)?;
        Ok(())
    }

    fn read_dir_entries(&mut self, dir_cluster: u32) -> Result<Vec<ParsedFatEntry>, FsError> {
        let (_, data) = self.read_dir_raw_bytes(dir_cluster)?;
        let total_slots = data.len() / DIR_ENTRY_SIZE;
        let mut entries = Vec::new();

        // In-progress LFN assembly state.
        let mut lfn_parts: Vec<(u8, [u16; 13])> = Vec::new();
        let mut lfn_checksum: Option<u8> = None;
        let mut lfn_first_slot: Option<usize> = None;
        let mut lfn_expected_next: u8 = 0;

        for slot in 0..total_slots {
            let raw = &data[slot * DIR_ENTRY_SIZE..(slot + 1) * DIR_ENTRY_SIZE];
            let first_byte = raw[0];
            if first_byte == 0x00 {
                break;
            }
            if first_byte == 0xE5 {
                lfn_parts.clear();
                lfn_checksum = None;
                lfn_first_slot = None;
                lfn_expected_next = 0;
                continue;
            }

            let attr = raw[11];
            if (attr & ATTR_LONG_NAME_MASK) == ATTR_LONG_NAME {
                let ord = first_byte;
                let seq = ord & 0x1F;
                let is_last = (ord & 0x40) != 0;
                let csum = raw[13];
                if is_last && seq >= 1 && seq <= 20 {
                    lfn_parts.clear();
                    lfn_parts.push((seq, extract_lfn_chunk(raw)));
                    lfn_checksum = Some(csum);
                    lfn_first_slot = Some(slot);
                    lfn_expected_next = seq - 1;
                } else if !is_last
                    && seq >= 1
                    && seq == lfn_expected_next
                    && lfn_checksum == Some(csum)
                {
                    lfn_parts.push((seq, extract_lfn_chunk(raw)));
                    lfn_expected_next = seq - 1;
                } else {
                    lfn_parts.clear();
                    lfn_checksum = None;
                    lfn_first_slot = None;
                    lfn_expected_next = 0;
                }
                continue;
            }

            // Skip volume label entries.
            if (attr & ATTR_VOLUME_ID) != 0 {
                lfn_parts.clear();
                lfn_checksum = None;
                lfn_first_slot = None;
                lfn_expected_next = 0;
                continue;
            }

            let mut sfn = [0u8; 11];
            sfn.copy_from_slice(&raw[0..11]);
            let nt_res = raw[12];
            let wrt_time = u16::from_le_bytes([raw[22], raw[23]]);
            let wrt_date = u16::from_le_bytes([raw[24], raw[25]]);
            let hi = u16::from_le_bytes([raw[20], raw[21]]) as u32;
            let lo = u16::from_le_bytes([raw[26], raw[27]]) as u32;
            let first_cluster = (hi << 16) | lo;
            let file_size = u32::from_le_bytes(raw[28..32].try_into().unwrap());

            let (name, first_slot) = if lfn_expected_next == 0
                && !lfn_parts.is_empty()
                && lfn_checksum == Some(sfn_checksum(&sfn))
            {
                lfn_parts.sort_by_key(|(seq, _)| *seq);
                let mut utf16 = Vec::with_capacity(lfn_parts.len() * 13);
                'outer: for (_, chunk) in &lfn_parts {
                    for &cu in chunk {
                        if cu == 0x0000 || cu == 0xFFFF {
                            break 'outer;
                        }
                        utf16.push(cu);
                    }
                }
                let decoded = String::from_utf16_lossy(&utf16);
                (decoded, lfn_first_slot.unwrap_or(slot))
            } else {
                (decode_sfn(&sfn, nt_res), slot)
            };

            lfn_parts.clear();
            lfn_checksum = None;
            lfn_first_slot = None;
            lfn_expected_next = 0;

            entries.push(ParsedFatEntry {
                name,
                sfn,
                attr,
                first_cluster,
                file_size,
                modified_ts: decode_fat_timestamp(wrt_date, wrt_time),
                first_slot,
                sfn_slot: slot,
            });
        }

        Ok(entries)
    }

    fn find_in_dir(
        &mut self,
        dir_cluster: u32,
        name: &str,
    ) -> Result<Option<ParsedFatEntry>, FsError> {
        let entries = self.read_dir_entries(dir_cluster)?;
        Ok(entries
            .into_iter()
            .find(|e| e.name != "." && e.name != ".." && fat_names_equal(&e.name, name)))
    }

    fn resolve_entry(&mut self, path: &str) -> Result<Option<ParsedFatEntry>, FsError> {
        let norm = normalize_path(path)?;
        if norm == "/" {
            return Ok(Some(ParsedFatEntry {
                name: String::from("/"),
                sfn: *b"           ",
                attr: ATTR_DIRECTORY,
                first_cluster: self.bpb.root_cluster,
                file_size: 0,
                modified_ts: 0,
                first_slot: 0,
                sfn_slot: 0,
            }));
        }
        let comps = path_components(&norm)?;
        let mut dir_cluster = self.bpb.root_cluster;
        for (idx, comp) in comps.iter().enumerate() {
            let entry = match self.find_in_dir(dir_cluster, comp)? {
                Some(e) => e,
                None => return Ok(None),
            };
            if idx + 1 == comps.len() {
                return Ok(Some(entry));
            }
            if !entry.is_dir() {
                return Err(FsError::NotADirectory);
            }
            dir_cluster = if entry.first_cluster < 2 {
                self.bpb.root_cluster
            } else {
                entry.first_cluster
            };
        }
        Ok(None)
    }

    fn resolve_dir_cluster(&mut self, path: &str) -> Result<u32, FsError> {
        let entry = self.resolve_entry(path)?.ok_or(FsError::NotFound)?;
        if !entry.is_dir() {
            return Err(FsError::NotADirectory);
        }
        Ok(if entry.first_cluster < 2 {
            self.bpb.root_cluster
        } else {
            entry.first_cluster
        })
    }

    fn update_sfn_entry(
        &mut self,
        dir_cluster: u32,
        sfn_slot: usize,
        first_cluster: u32,
        file_size: u32,
    ) -> Result<(), FsError> {
        let (chain, data) = self.read_dir_raw_bytes(dir_cluster)?;
        let off = sfn_slot * DIR_ENTRY_SIZE;
        if off + DIR_ENTRY_SIZE > data.len() {
            return Err(FsError::Corrupted("SFN slot out of bounds"));
        }
        let mut raw = [0u8; DIR_ENTRY_SIZE];
        raw.copy_from_slice(&data[off..off + DIR_ENTRY_SIZE]);
        let (date, time) = default_fat_date_time();
        raw[20..22].copy_from_slice(&((first_cluster >> 16) as u16).to_le_bytes());
        raw[22..24].copy_from_slice(&time.to_le_bytes());
        raw[24..26].copy_from_slice(&date.to_le_bytes());
        raw[26..28].copy_from_slice(&((first_cluster & 0xFFFF) as u16).to_le_bytes());
        raw[28..32].copy_from_slice(&file_size.to_le_bytes());
        self.write_dir_slot(&chain, sfn_slot, &raw)
    }

    fn insert_dir_entry(
        &mut self,
        dir_cluster: u32,
        name: &str,
        attr: u8,
        first_cluster: u32,
        file_size: u32,
    ) -> Result<(), FsError> {
        let existing_entries = self.read_dir_entries(dir_cluster)?;
        let existing_sfns: Vec<[u8; 11]> = existing_entries.iter().map(|e| e.sfn).collect();

        let (sfn, lfn_entries) = match try_exact_83(name) {
            Some(exact) => (exact, Vec::new()),
            None => {
                let alias = generate_short_alias(name, &existing_sfns);
                let lfns = build_lfn_entries(name, &alias);
                (alias, lfns)
            }
        };

        let mut sfn_raw = [0u8; DIR_ENTRY_SIZE];
        sfn_raw[0..11].copy_from_slice(&sfn);
        sfn_raw[11] = attr;
        let (date, time) = default_fat_date_time();
        sfn_raw[14..16].copy_from_slice(&time.to_le_bytes());
        sfn_raw[16..18].copy_from_slice(&date.to_le_bytes());
        sfn_raw[18..20].copy_from_slice(&date.to_le_bytes());
        sfn_raw[20..22].copy_from_slice(&((first_cluster >> 16) as u16).to_le_bytes());
        sfn_raw[22..24].copy_from_slice(&time.to_le_bytes());
        sfn_raw[24..26].copy_from_slice(&date.to_le_bytes());
        sfn_raw[26..28].copy_from_slice(&((first_cluster & 0xFFFF) as u16).to_le_bytes());
        sfn_raw[28..32].copy_from_slice(&file_size.to_le_bytes());

        let mut records_to_write = lfn_entries;
        records_to_write.push(sfn_raw);
        let needed_slots = records_to_write.len();

        let (mut chain, mut data) = self.read_dir_raw_bytes(dir_cluster)?;

        let find_run = |buf: &[u8], needed: usize| -> Option<usize> {
            let slots = buf.len() / DIR_ENTRY_SIZE;
            let mut run = 0usize;
            let mut run_begin = 0usize;
            for slot in 0..slots {
                let b0 = buf[slot * DIR_ENTRY_SIZE];
                if b0 == 0x00 || b0 == 0xE5 {
                    if run == 0 {
                        run_begin = slot;
                    }
                    run += 1;
                    if run == needed {
                        return Some(run_begin);
                    }
                } else {
                    run = 0;
                }
            }
            None
        };

        let target_start = loop {
            if let Some(s) = find_run(&data, needed_slots) {
                break s;
            }
            // Grow directory by allocating a new zeroed cluster and linking it to the chain.
            let new_clusters = self.alloc_clusters(1)?;
            let new_c = new_clusters[0];
            let zero_cluster = vec![0u8; self.bpb.cluster_size_bytes()];
            self.write_cluster(new_c, &zero_cluster)?;
            let last_c = *chain.last().ok_or(FsError::Corrupted("empty dir chain"))?;
            self.write_fat_entry(last_c, new_c)?;
            chain.push(new_c);
            data.extend_from_slice(&zero_cluster);
        };

        // Ensure no 0x00 end-of-directory sentinel precedes `target_start`.
        for slot in 0..target_start {
            if data[slot * DIR_ENTRY_SIZE] == 0x00 {
                let mut tombstone = [0u8; DIR_ENTRY_SIZE];
                tombstone[0] = 0xE5;
                self.write_dir_slot(&chain, slot, &tombstone)?;
            }
        }

        for (i, rec) in records_to_write.iter().enumerate() {
            self.write_dir_slot(&chain, target_start + i, rec)?;
        }

        Ok(())
    }

    fn mark_entry_deleted(
        &mut self,
        dir_cluster: u32,
        first_slot: usize,
        sfn_slot: usize,
    ) -> Result<(), FsError> {
        let (chain, data) = self.read_dir_raw_bytes(dir_cluster)?;
        for slot in first_slot..=sfn_slot {
            let off = slot * DIR_ENTRY_SIZE;
            if off + DIR_ENTRY_SIZE > data.len() {
                break;
            }
            let mut raw = [0u8; DIR_ENTRY_SIZE];
            raw.copy_from_slice(&data[off..off + DIR_ENTRY_SIZE]);
            raw[0] = 0xE5;
            self.write_dir_slot(&chain, slot, &raw)?;
        }
        Ok(())
    }

    fn update_dotdot_cluster(&mut self, dir_cluster: u32, new_parent_cluster: u32) -> Result<(), FsError> {
        let (chain, data) = self.read_dir_raw_bytes(dir_cluster)?;
        let dotdot_target = if new_parent_cluster == self.bpb.root_cluster {
            0
        } else {
            new_parent_cluster
        };
        let slots = data.len() / DIR_ENTRY_SIZE;
        for slot in 0..slots.min(4) {
            let off = slot * DIR_ENTRY_SIZE;
            if &data[off..off + 11] == b"..         " {
                let mut raw = [0u8; DIR_ENTRY_SIZE];
                raw.copy_from_slice(&data[off..off + DIR_ENTRY_SIZE]);
                raw[20..22].copy_from_slice(&((dotdot_target >> 16) as u16).to_le_bytes());
                raw[26..28].copy_from_slice(&((dotdot_target & 0xFFFF) as u16).to_le_bytes());
                self.write_dir_slot(&chain, slot, &raw)?;
                break;
            }
        }
        Ok(())
    }
}

impl<D: BlockDevice> FileSystem for Fat32Fs<D> {
    fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let dir_cluster = self.resolve_dir_cluster(path)?;
        let entries = self.read_dir_entries(dir_cluster)?;
        let mut out = Vec::new();
        for e in entries {
            if e.name == "." || e.name == ".." {
                continue;
            }
            let is_dir = e.is_dir();
            out.push(DirEntry {
                name: e.name,
                is_dir,
                size: if is_dir { 0 } else { e.file_size as u64 },
                modified_ts: e.modified_ts,
            });
        }
        Ok(out)
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        let entry = self.resolve_entry(path)?.ok_or(FsError::NotFound)?;
        if entry.is_dir() {
            return Err(FsError::IsADirectory);
        }
        if entry.file_size == 0 || entry.first_cluster < 2 {
            return Ok(Vec::new());
        }

        let chain = self.read_cluster_chain(entry.first_cluster)?;
        let csize = self.bpb.cluster_size_bytes();
        let total_size = entry.file_size as usize;
        let mut out = Vec::with_capacity(total_size);
        let mut cluster_buf = vec![0u8; csize];
        let mut remaining = total_size;

        for &c in &chain {
            if remaining == 0 {
                break;
            }
            self.read_cluster(c, &mut cluster_buf)?;
            let take = remaining.min(csize);
            out.extend_from_slice(&cluster_buf[..take]);
            remaining -= take;
        }

        if remaining != 0 {
            return Err(FsError::Corrupted("FAT32 cluster chain shorter than file_size"));
        }
        Ok(out)
    }

    fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        let parent_cluster = self.resolve_dir_cluster(&parent_path)?;

        let existing = self.find_in_dir(parent_cluster, &name)?;
        if let Some(ref e) = existing {
            if e.is_dir() {
                return Err(FsError::IsADirectory);
            }
        }

        let file_size = u32::try_from(data.len()).map_err(|_| FsError::NoSpace)?;
        let csize = self.bpb.cluster_size_bytes();
        let clusters_needed = div_ceil_usize(data.len(), csize) as u32;

        // Free old chain only after checking if enough space exists (or before if tight).
        let old_chain_len = if let Some(ref e) = existing {
            if e.first_cluster >= 2 {
                self.read_cluster_chain(e.first_cluster)?.len() as u32
            } else {
                0
            }
        } else {
            0
        };

        if clusters_needed > self.free_count.saturating_add(old_chain_len) {
            return Err(FsError::NoSpace);
        }

        let mut freed_old = false;
        if clusters_needed > self.free_count {
            if let Some(ref e) = existing {
                if e.first_cluster >= 2 {
                    self.free_cluster_chain(e.first_cluster)?;
                    freed_old = true;
                }
            }
        }

        let new_clusters = self.alloc_clusters(clusters_needed)?;
        let mut cluster_buf = vec![0u8; csize];
        for (i, &c) in new_clusters.iter().enumerate() {
            cluster_buf.fill(0);
            let start = i * csize;
            let end = (start + csize).min(data.len());
            if start < end {
                cluster_buf[..end - start].copy_from_slice(&data[start..end]);
            }
            self.write_cluster(c, &cluster_buf)?;
        }

        let first_cluster = new_clusters.first().copied().unwrap_or(0);
        if let Some(ref e) = existing {
            self.update_sfn_entry(parent_cluster, e.sfn_slot, first_cluster, file_size)?;
            if !freed_old && e.first_cluster >= 2 {
                self.free_cluster_chain(e.first_cluster)?;
            }
        } else {
            self.insert_dir_entry(
                parent_cluster,
                &name,
                ATTR_ARCHIVE,
                first_cluster,
                file_size,
            )?;
        }

        self.flush_fsinfo()?;
        self.dev.flush()?;
        Ok(())
    }

    fn create_dir(&mut self, path: &str) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        let parent_cluster = self.resolve_dir_cluster(&parent_path)?;

        if self.find_in_dir(parent_cluster, &name)?.is_some() {
            return Err(FsError::AlreadyExists);
        }

        let new_clusters = self.alloc_clusters(1)?;
        let new_c = new_clusters[0];
        let (date, time) = default_fat_date_time();

        let mut dir_buf = vec![0u8; self.bpb.cluster_size_bytes()];
        // Entry 0: "."
        dir_buf[0..11].copy_from_slice(b".          ");
        dir_buf[11] = ATTR_DIRECTORY;
        dir_buf[14..16].copy_from_slice(&time.to_le_bytes());
        dir_buf[16..18].copy_from_slice(&date.to_le_bytes());
        dir_buf[18..20].copy_from_slice(&date.to_le_bytes());
        dir_buf[20..22].copy_from_slice(&((new_c >> 16) as u16).to_le_bytes());
        dir_buf[22..24].copy_from_slice(&time.to_le_bytes());
        dir_buf[24..26].copy_from_slice(&date.to_le_bytes());
        dir_buf[26..28].copy_from_slice(&((new_c & 0xFFFF) as u16).to_le_bytes());

        // Entry 1: ".." (cluster 0 if parent is root directory per FATGEN103)
        let dotdot_c = if parent_cluster == self.bpb.root_cluster {
            0
        } else {
            parent_cluster
        };
        dir_buf[32..43].copy_from_slice(b"..         ");
        dir_buf[43] = ATTR_DIRECTORY;
        dir_buf[46..48].copy_from_slice(&time.to_le_bytes());
        dir_buf[48..50].copy_from_slice(&date.to_le_bytes());
        dir_buf[50..52].copy_from_slice(&date.to_le_bytes());
        dir_buf[52..54].copy_from_slice(&((dotdot_c >> 16) as u16).to_le_bytes());
        dir_buf[54..56].copy_from_slice(&time.to_le_bytes());
        dir_buf[56..58].copy_from_slice(&date.to_le_bytes());
        dir_buf[58..60].copy_from_slice(&((dotdot_c & 0xFFFF) as u16).to_le_bytes());

        self.write_cluster(new_c, &dir_buf)?;
        self.insert_dir_entry(parent_cluster, &name, ATTR_DIRECTORY, new_c, 0)?;

        self.flush_fsinfo()?;
        self.dev.flush()?;
        Ok(())
    }

    fn remove(&mut self, path: &str) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        let parent_cluster = self.resolve_dir_cluster(&parent_path)?;
        let entry = self
            .find_in_dir(parent_cluster, &name)?
            .ok_or(FsError::NotFound)?;

        if entry.is_dir() {
            let sub_cluster = if entry.first_cluster < 2 {
                self.bpb.root_cluster
            } else {
                entry.first_cluster
            };
            let sub_entries = self.read_dir_entries(sub_cluster)?;
            if sub_entries
                .iter()
                .any(|e| e.name != "." && e.name != "..")
            {
                return Err(FsError::DirectoryNotEmpty);
            }
        }

        self.mark_entry_deleted(parent_cluster, entry.first_slot, entry.sfn_slot)?;
        if entry.first_cluster >= 2 {
            self.free_cluster_chain(entry.first_cluster)?;
        }

        self.flush_fsinfo()?;
        self.dev.flush()?;
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let norm_from = normalize_path(from)?;
        let norm_to = normalize_path(to)?;
        if norm_from == "/" || norm_to == "/" {
            return Err(FsError::InvalidPath);
        }
        if fat_names_equal(&norm_from, &norm_to) {
            let _ = self.resolve_entry(&norm_from)?.ok_or(FsError::NotFound)?;
            return Ok(());
        }
        if norm_to
            .to_ascii_lowercase()
            .starts_with(&(norm_from.to_ascii_lowercase() + "/"))
        {
            return Err(FsError::InvalidPath);
        }

        let (src_parent_path, src_name) = split_parent_name(&norm_from)?;
        let (dst_parent_path, dst_name) = split_parent_name(&norm_to)?;
        validate_entry_name(&dst_name)?;

        let src_parent = self.resolve_dir_cluster(&src_parent_path)?;
        let dst_parent = self.resolve_dir_cluster(&dst_parent_path)?;
        let src_entry = self
            .find_in_dir(src_parent, &src_name)?
            .ok_or(FsError::NotFound)?;

        if let Some(dst_entry) = self.find_in_dir(dst_parent, &dst_name)? {
            if src_entry.is_dir() && !dst_entry.is_dir() {
                return Err(FsError::NotADirectory);
            }
            if !src_entry.is_dir() && dst_entry.is_dir() {
                return Err(FsError::IsADirectory);
            }
            if dst_entry.is_dir() {
                let sub = self.read_dir_entries(dst_entry.first_cluster)?;
                if sub.iter().any(|e| e.name != "." && e.name != "..") {
                    return Err(FsError::DirectoryNotEmpty);
                }
            }
            self.mark_entry_deleted(dst_parent, dst_entry.first_slot, dst_entry.sfn_slot)?;
            if dst_entry.first_cluster >= 2 {
                self.free_cluster_chain(dst_entry.first_cluster)?;
            }
        }

        // Remove old directory entry and create new entry pointing to the same cluster chain.
        self.mark_entry_deleted(src_parent, src_entry.first_slot, src_entry.sfn_slot)?;
        self.insert_dir_entry(
            dst_parent,
            &dst_name,
            src_entry.attr,
            src_entry.first_cluster,
            src_entry.file_size,
        )?;

        if src_entry.is_dir() && src_parent != dst_parent && src_entry.first_cluster >= 2 {
            self.update_dotdot_cluster(src_entry.first_cluster, dst_parent)?;
        }

        self.flush_fsinfo()?;
        self.dev.flush()?;
        Ok(())
    }

    fn stat(&mut self, path: &str) -> Result<DirEntry, FsError> {
        let entry = self.resolve_entry(path)?.ok_or(FsError::NotFound)?;
        let is_dir = entry.is_dir();
        Ok(DirEntry {
            name: entry.name,
            is_dir,
            size: if is_dir {
                0
            } else {
                entry.file_size as u64
            },
            modified_ts: entry.modified_ts,
        })
    }

    fn fs_stats(&mut self) -> Result<FsStats, FsError> {
        let csize = self.bpb.cluster_size_bytes() as u64;
        let total_bytes = (self.bpb.cluster_count() as u64).saturating_mul(csize);
        let free_bytes = (self.free_count as u64).saturating_mul(csize).min(total_bytes);
        let used_bytes = total_bytes.saturating_sub(free_bytes);
        Ok(FsStats {
            fs_type: String::from("fat32"),
            label: self.bpb.label_str(),
            total_bytes,
            used_bytes,
            free_bytes,
        })
    }

    fn sync(&mut self) -> Result<(), FsError> {
        self.flush_fsinfo()?;
        self.dev.flush()?;
        Ok(())
    }

    fn write_file_contiguous(&mut self, path: &str, data: &[u8]) -> Result<u64, FsError> {
        Fat32Fs::write_file_contiguous(self, path, data)
    }

    fn file_first_lba(&mut self, path: &str) -> Option<u64> {
        Fat32Fs::file_first_lba(self, path)
    }
}
