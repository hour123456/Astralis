//! IEEE 802.3 CRC32, GPT & MBR Partition Reader/Writer, Dual-Boot BIOS+UEFI Formatter,
//! and bounds-checked [`PartitionBlockDevice`].

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use astralis_abi::{BlockDevice, HalError, StorageDeviceInfo};

use crate::hw::SECTOR_SIZE_512;

/// Convenience alias matching Astralis storage APIs (`BlockError == astralis_abi::HalError`).
pub type BlockError = HalError;

// ============================================================================
// IEEE 802.3 CRC32 (Compile-Time Table)
// ============================================================================

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut j = 0;
        while j < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320u32 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            j += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Incrementally updates a running IEEE 802.3 CRC32 checksum (pass `0` initially).
pub fn crc32_update(initial: u32, data: &[u8]) -> u32 {
    let mut crc = !initial;
    for &b in data {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}

/// Computes the IEEE 802.3 CRC32 checksum of `data` (standard test vector `"123456789"` -> `0xCBF43926`).
pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

// ============================================================================
// UEFI Mixed-Endian GUID Representation & Well-Known Partition Type GUIDs
// ============================================================================

/// 16-byte UEFI / GPT GUID stored in standard on-disk mixed-endian byte order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    /// All-zero unused partition GUID.
    pub const ZERO: Self = Self([0u8; 16]);

    /// Constructs an on-disk mixed-endian GPT GUID from canonical RFC 4122 / UEFI fields.
    pub const fn from_fields(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Self {
        let b1 = d1.to_le_bytes();
        let b2 = d2.to_le_bytes();
        let b3 = d3.to_le_bytes();
        Self([
            b1[0], b1[1], b1[2], b1[3], b2[0], b2[1], b3[0], b3[1], d4[0], d4[1], d4[2], d4[3],
            d4[4], d4[5], d4[6], d4[7],
        ])
    }

    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub const fn is_zero(&self) -> bool {
        let mut i = 0;
        while i < 16 {
            if self.0[i] != 0 {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Parses a canonical `XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX` GUID string.
    pub fn parse(s: &str) -> Option<Self> {
        let bytes = s.as_bytes();
        if bytes.len() != 36
            || bytes[8] != b'-'
            || bytes[13] != b'-'
            || bytes[18] != b'-'
            || bytes[23] != b'-'
        {
            return None;
        }
        let d1 = parse_hex_u32(&s[0..8])?;
        let d2 = parse_hex_u16(&s[9..13])?;
        let d3 = parse_hex_u16(&s[14..18])?;
        let d4_0 = parse_hex_u8(&s[19..21])?;
        let d4_1 = parse_hex_u8(&s[21..23])?;
        let mut d4 = [0u8; 8];
        d4[0] = d4_0;
        d4[1] = d4_1;
        for i in 0..6 {
            let off = 24 + i * 2;
            d4[2 + i] = parse_hex_u8(&s[off..off + 2])?;
        }
        Some(Self::from_fields(d1, d2, d3, d4))
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let d2 = u16::from_le_bytes([b[4], b[5]]);
        let d3 = u16::from_le_bytes([b[6], b[7]]);
        write!(
            f,
            "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
            d1, d2, d3, b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )
    }
}

fn parse_hex_u8(s: &str) -> Option<u8> {
    u8::from_str_radix(s, 16).ok()
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    u16::from_str_radix(s, 16).ok()
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

/// BIOS Boot Partition GUID (`21686148-6449-6E6F-744E-656564454649`, raw ASCII `"Hah!IdontNeedEFI"`).
pub const BIOS_BOOT_GUID: Guid = Guid::from_fields(
    0x2168_6148,
    0x6449,
    0x6E6F,
    [0x74, 0x4E, 0x65, 0x65, 0x64, 0x45, 0x46, 0x49],
);

/// UEFI EFI System Partition (ESP) GUID (`C12A7328-F81F-11D2-BA4B-00A0C93EC93B`).
pub const EFI_SYSTEM_GUID: Guid = Guid::from_fields(
    0xC12A_7328,
    0xF81F,
    0x11D2,
    [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B],
);

/// Astralis OS Native Root Filesystem (AstralisFS) Partition GUID (`A57A1150-524F-4F54-8001-41535452414C`).
pub const ASTRALIS_ROOT_GUID: Guid = Guid::from_fields(
    0xA57A_1150,
    0x524F,
    0x4F54,
    [0x80, 0x01, 0x41, 0x53, 0x54, 0x52, 0x41, 0x4C],
);

/// Microsoft Basic Data Partition GUID (`EBD0A0A2-B9E5-4433-87C0-68B6B72699C7`).
pub const MICROSOFT_BASIC_DATA_GUID: Guid = Guid::from_fields(
    0xEBD0_A0A2,
    0xB9E5,
    0x4433,
    [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7],
);

/// Linux Filesystem Data Partition GUID (`0FC63DAF-8483-4772-8E79-3D69D8477DE4`).
pub const LINUX_FILESYSTEM_GUID: Guid = Guid::from_fields(
    0x0FC6_3DAF,
    0x8483,
    0x4772,
    [0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4],
);

// ============================================================================
// MBR & GPT Format Constants
// ============================================================================

/// Standard MBR boot signature bytes at offset `0x1FE..0x200`.
pub const MBR_SIGNATURE: [u8; 2] = [0x55, 0xAA];
/// MBR partition table offset (`0x1BE`, 4 entries × 16 bytes = 64 bytes).
pub const MBR_PARTITION_TABLE_OFFSET: usize = 0x1BE;
/// Maximum MBR bootstrap code size preceding disk signature (`0x000..0x1B8` = 440 bytes).
pub const MBR_BOOT_CODE_MAX_LEN: usize = 440;
/// Offset of `boot-bios` `MbrPatchHeader` (`b"AMBR"`) inside the 440-byte MBR boot code.
pub const MBR_AMBR_OFFSET: usize = 0x01A8;
/// Magic bytes of `boot-bios` `MbrPatchHeader`.
pub const MBR_AMBR_MAGIC: [u8; 4] = *b"AMBR";
/// Protective GPT MBR partition type byte (`0xEE`).
pub const MBR_TYPE_GPT_PROTECTIVE: u8 = 0xEE;

/// GPT Header signature bytes (`"EFI PART"`).
pub const GPT_SIGNATURE: [u8; 8] = *b"EFI PART";
/// GPT Revision 1.0 (`0x0001_0000`).
pub const GPT_REVISION_1_0: u32 = 0x0001_0000;
/// Standard GPT header size (92 bytes).
pub const GPT_HEADER_SIZE: u32 = 92;
/// Standard GPT partition entry count (128 entries = 32 × 512B sectors).
pub const GPT_DEFAULT_ENTRY_COUNT: u32 = 128;
/// Standard GPT partition entry size (128 bytes).
pub const GPT_DEFAULT_ENTRY_SIZE: u32 = 128;
/// Number of 512-byte sectors occupied by the standard 128-entry GPT partition array.
pub const GPT_ENTRY_SECTORS: u64 = 32;
/// First usable LBA after Protective MBR (0), Primary Header (1), and 32 entry sectors (2..=33).
pub const GPT_FIRST_USABLE_LBA: u64 = 34;
/// Standard 1 MiB alignment boundary for Partition 2 (EFI System Partition).
pub const GPT_ESP_START_LBA: u64 = 2048;
/// Ending LBA (inclusive) for Partition 1 (BIOS Boot Partition: LBA `34..=2047`).
pub const GPT_BIOS_BOOT_END_LBA: u64 = GPT_ESP_START_LBA - 1;
/// GPT Attribute Bit 2: Legacy BIOS Bootable.
pub const GPT_ATTR_LEGACY_BIOS_BOOTABLE: u64 = 1 << 2;

/// Sectors per MiB for 512-byte sectors (`1024 * 1024 / 512 = 2048`).
const SECTORS_PER_MIB: u64 = 2048;
/// Threshold disk size (96 MiB) above which ESP is allocated a full 64 MiB.
const FULL_ESP_DISK_THRESHOLD_SECTORS: u64 = 96 * SECTORS_PER_MIB;
/// Full EFI System Partition size (64 MiB).
const FULL_ESP_SECTORS: u64 = 64 * SECTORS_PER_MIB;
/// Compact EFI System Partition size (16 MiB) for disks in `32..96 MiB`.
const MEDIUM_ESP_SECTORS: u64 = 16 * SECTORS_PER_MIB;
/// Small EFI System Partition size (4 MiB) for tiny test disks in `8..32 MiB`.
const SMALL_ESP_SECTORS: u64 = 4 * SECTORS_PER_MIB;

// ============================================================================
// Partition Table Types
// ============================================================================

/// Detected disk partitioning scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionScheme {
    None,
    Mbr,
    Gpt,
}

/// High-level semantic classification of a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionKind {
    BiosBoot,
    EfiSystem,
    AstralisRoot,
    Fat32,
    LinuxFilesystem,
    BasicData,
    ProtectiveGpt,
    Other,
}

impl PartitionKind {
    pub const fn from_gpt_guid(guid: Guid) -> Self {
        if guid.0[0] == BIOS_BOOT_GUID.0[0] && guids_eq(guid, BIOS_BOOT_GUID) {
            Self::BiosBoot
        } else if guids_eq(guid, EFI_SYSTEM_GUID) {
            Self::EfiSystem
        } else if guids_eq(guid, ASTRALIS_ROOT_GUID) {
            Self::AstralisRoot
        } else if guids_eq(guid, LINUX_FILESYSTEM_GUID) {
            Self::LinuxFilesystem
        } else if guids_eq(guid, MICROSOFT_BASIC_DATA_GUID) {
            Self::BasicData
        } else {
            Self::Other
        }
    }

    pub const fn from_mbr_type(ty: u8) -> Self {
        match ty {
            0x0B | 0x0C => Self::Fat32,
            0xEF => Self::EfiSystem,
            0x83 => Self::LinuxFilesystem,
            0x07 => Self::BasicData,
            0xEE => Self::ProtectiveGpt,
            _ => Self::Other,
        }
    }
}

const fn guids_eq(a: Guid, b: Guid) -> bool {
    let mut i = 0;
    while i < 16 {
        if a.0[i] != b.0[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Unified descriptor for a single MBR or GPT partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionEntry {
    /// 1-based partition number (`1`, `2`, `3`, ...).
    pub index: u32,
    pub scheme: PartitionScheme,
    pub kind: PartitionKind,
    pub type_guid: Guid,
    pub unique_guid: Guid,
    pub mbr_type: u8,
    pub bootable: bool,
    pub start_lba: u64,
    /// Inclusive ending LBA (`start_lba + sector_count - 1`).
    pub end_lba: u64,
    pub sector_count: u64,
    pub attributes: u64,
    pub name: String,
}

/// Decoded GPT Header (Primary at LBA 1 or Backup at `total_sectors - 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GptHeader {
    pub revision: u32,
    pub header_size: u32,
    pub header_crc32: u32,
    pub my_lba: u64,
    pub alternate_lba: u64,
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub disk_guid: Guid,
    pub partition_entry_lba: u64,
    pub num_partition_entries: u32,
    pub size_of_partition_entry: u32,
    pub partition_entry_array_crc32: u32,
}

impl GptHeader {
    /// Parses and validates a 512-byte GPT header sector, checking signature, size, and IEEE CRC32.
    pub fn parse_and_verify(sector: &[u8]) -> Option<Self> {
        if sector.len() < GPT_HEADER_SIZE as usize {
            return None;
        }
        if sector[0..8] != GPT_SIGNATURE {
            return None;
        }
        let revision = read_le_u32(sector, 8);
        let header_size = read_le_u32(sector, 12);
        if header_size < GPT_HEADER_SIZE || (header_size as usize) > sector.len() {
            return None;
        }
        let stored_crc = read_le_u32(sector, 16);

        // Compute CRC32 over `sector[0..header_size]` with bytes `16..20` treated as zero.
        let mut hdr_copy = vec![0u8; header_size as usize];
        hdr_copy.copy_from_slice(&sector[..header_size as usize]);
        hdr_copy[16..20].fill(0);
        if crc32(&hdr_copy) != stored_crc {
            return None;
        }

        let my_lba = read_le_u64(sector, 24);
        let alternate_lba = read_le_u64(sector, 32);
        let first_usable_lba = read_le_u64(sector, 40);
        let last_usable_lba = read_le_u64(sector, 48);
        let mut disk_guid_bytes = [0u8; 16];
        disk_guid_bytes.copy_from_slice(&sector[56..72]);
        let partition_entry_lba = read_le_u64(sector, 72);
        let num_partition_entries = read_le_u32(sector, 80);
        let size_of_partition_entry = read_le_u32(sector, 84);
        let partition_entry_array_crc32 = read_le_u32(sector, 88);

        if size_of_partition_entry < 128
            || (size_of_partition_entry % 8) != 0
            || num_partition_entries == 0
            || num_partition_entries > 1024
        {
            return None;
        }

        Some(Self {
            revision,
            header_size,
            header_crc32: stored_crc,
            my_lba,
            alternate_lba,
            first_usable_lba,
            last_usable_lba,
            disk_guid: Guid(disk_guid_bytes),
            partition_entry_lba,
            num_partition_entries,
            size_of_partition_entry,
            partition_entry_array_crc32,
        })
    }

    /// Serializes this GPT header into a 512-byte sector and fills in the valid IEEE 802.3 CRC32.
    pub fn to_sector_bytes(&mut self) -> [u8; 512] {
        let mut sec = [0u8; 512];
        sec[0..8].copy_from_slice(&GPT_SIGNATURE);
        sec[8..12].copy_from_slice(&self.revision.to_le_bytes());
        sec[12..16].copy_from_slice(&self.header_size.to_le_bytes());
        // bytes 16..20 zeroed for CRC computation
        // bytes 20..24 reserved = 0
        sec[24..32].copy_from_slice(&self.my_lba.to_le_bytes());
        sec[32..40].copy_from_slice(&self.alternate_lba.to_le_bytes());
        sec[40..48].copy_from_slice(&self.first_usable_lba.to_le_bytes());
        sec[48..56].copy_from_slice(&self.last_usable_lba.to_le_bytes());
        sec[56..72].copy_from_slice(&self.disk_guid.0);
        sec[72..80].copy_from_slice(&self.partition_entry_lba.to_le_bytes());
        sec[80..84].copy_from_slice(&self.num_partition_entries.to_le_bytes());
        sec[84..88].copy_from_slice(&self.size_of_partition_entry.to_le_bytes());
        sec[88..92].copy_from_slice(&self.partition_entry_array_crc32.to_le_bytes());

        let computed = crc32(&sec[..self.header_size as usize]);
        self.header_crc32 = computed;
        sec[16..20].copy_from_slice(&computed.to_le_bytes());
        sec
    }
}

/// Complete parsed partition table result returned by [`try_parse_partitions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPartitionTable {
    pub scheme: PartitionScheme,
    pub gpt_header: Option<GptHeader>,
    /// `true` if Primary GPT was corrupt and entries were recovered from the Backup GPT.
    pub recovered_from_backup: bool,
    pub entries: Vec<PartitionEntry>,
}

/// Result returned by [`format_disk_gpt_dual_boot`], giving installers exact partition bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualBootLayout {
    pub disk_guid: Guid,
    pub total_sectors: u64,
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub bios_boot: PartitionEntry,
    pub esp: PartitionEntry,
    pub root: PartitionEntry,
}

// ============================================================================
// Partition Reader (GPT with Backup Fallback + MBR)
// ============================================================================

/// Parses all partitions from `dev` (supporting both GPT and MBR), returning an empty `Vec`
/// if the disk is unpartitioned or unreadable.
pub fn parse_partitions<D: BlockDevice + ?Sized>(dev: &mut D) -> Vec<PartitionEntry> {
    try_parse_partitions(dev)
        .map(|tbl| tbl.entries)
        .unwrap_or_default()
}

/// Parses and validates MBR or GPT partitions from `dev`, automatically falling back to the
/// Backup GPT header at `total_sectors - 1` if the Primary GPT header at LBA 1 is corrupted.
pub fn try_parse_partitions<D: BlockDevice + ?Sized>(
    dev: &mut D,
) -> Result<ParsedPartitionTable, BlockError> {
    let sec_sz = dev.sector_size();
    let total_sectors = dev.sector_count();
    if sec_sz < SECTOR_SIZE_512 || total_sectors < 2 {
        return Ok(ParsedPartitionTable {
            scheme: PartitionScheme::None,
            gpt_header: None,
            recovered_from_backup: false,
            entries: Vec::new(),
        });
    }

    let mut lba0 = vec![0u8; sec_sz];
    dev.read_sectors(0, &mut lba0)?;

    let has_mbr_sig = lba0[510] == MBR_SIGNATURE[0] && lba0[511] == MBR_SIGNATURE[1];
    let has_protective_mbr = has_mbr_sig && mbr_contains_protective_gpt(&lba0);

    // 1. Try Primary GPT Header at LBA 1 (even if MBR lacks 0xEE, e.g., hybrid GPT).
    if total_sectors >= 68 {
        let mut lba1 = vec![0u8; sec_sz];
        if dev.read_sectors(1, &mut lba1).is_ok() {
            if let Some(hdr) = GptHeader::parse_and_verify(&lba1) {
                if hdr.my_lba == 1 {
                    if let Ok(entries) = read_and_verify_gpt_entries(dev, &hdr) {
                        return Ok(ParsedPartitionTable {
                            scheme: PartitionScheme::Gpt,
                            gpt_header: Some(hdr),
                            recovered_from_backup: false,
                            entries,
                        });
                    }
                }
            }
        }

        // 2. If Primary GPT failed/corrupted, attempt automatic recovery from Backup GPT at `total_sectors - 1`.
        if has_protective_mbr {
            let backup_lba = total_sectors - 1;
            let mut backup_sec = vec![0u8; sec_sz];
            if dev.read_sectors(backup_lba, &mut backup_sec).is_ok() {
                if let Some(hdr) = GptHeader::parse_and_verify(&backup_sec) {
                    if hdr.my_lba == backup_lba {
                        if let Ok(entries) = read_and_verify_gpt_entries(dev, &hdr) {
                            return Ok(ParsedPartitionTable {
                                scheme: PartitionScheme::Gpt,
                                gpt_header: Some(hdr),
                                recovered_from_backup: true,
                                entries,
                            });
                        }
                    }
                }
            }
        }
    }

    // 3. Fall back to classic 4-entry MBR parsing.
    if has_mbr_sig && !has_protective_mbr {
        let entries = parse_mbr_entries(&lba0);
        if !entries.is_empty() {
            return Ok(ParsedPartitionTable {
                scheme: PartitionScheme::Mbr,
                gpt_header: None,
                recovered_from_backup: false,
                entries,
            });
        }
    }

    Ok(ParsedPartitionTable {
        scheme: PartitionScheme::None,
        gpt_header: None,
        recovered_from_backup: false,
        entries: Vec::new(),
    })
}

fn mbr_contains_protective_gpt(lba0: &[u8]) -> bool {
    for i in 0..4 {
        let off = MBR_PARTITION_TABLE_OFFSET + i * 16;
        if lba0[off + 4] == MBR_TYPE_GPT_PROTECTIVE {
            return true;
        }
    }
    false
}

fn parse_mbr_entries(lba0: &[u8]) -> Vec<PartitionEntry> {
    let mut entries = Vec::new();
    for i in 0..4usize {
        let off = MBR_PARTITION_TABLE_OFFSET + i * 16;
        let boot_ind = lba0[off];
        let part_type = lba0[off + 4];
        let start_lba = read_le_u32(lba0, off + 8) as u64;
        let sector_count = read_le_u32(lba0, off + 12) as u64;

        if part_type == 0 || sector_count == 0 {
            continue;
        }

        entries.push(PartitionEntry {
            index: (i + 1) as u32,
            scheme: PartitionScheme::Mbr,
            kind: PartitionKind::from_mbr_type(part_type),
            type_guid: Guid::ZERO,
            unique_guid: Guid::ZERO,
            mbr_type: part_type,
            bootable: (boot_ind & 0x80) != 0,
            start_lba,
            end_lba: start_lba + sector_count - 1,
            sector_count,
            attributes: 0,
            name: format!("MBR Partition {}", i + 1),
        });
    }
    entries
}

fn read_and_verify_gpt_entries<D: BlockDevice + ?Sized>(
    dev: &mut D,
    hdr: &GptHeader,
) -> Result<Vec<PartitionEntry>, BlockError> {
    let sec_sz = dev.sector_size();
    let entry_size = hdr.size_of_partition_entry as usize;
    let entry_count = hdr.num_partition_entries as usize;
    let total_bytes = entry_count
        .checked_mul(entry_size)
        .ok_or(HalError::InvalidParam)?;
    let sectors_needed = (total_bytes + sec_sz - 1) / sec_sz;

    let mut raw = vec![0u8; sectors_needed * sec_sz];
    dev.read_sectors(hdr.partition_entry_lba, &mut raw)?;

    if crc32(&raw[..total_bytes]) != hdr.partition_entry_array_crc32 {
        return Err(HalError::IoError);
    }

    let mut out = Vec::new();
    for idx in 0..entry_count {
        let off = idx * entry_size;
        let slice = &raw[off..off + entry_size];

        let mut type_bytes = [0u8; 16];
        type_bytes.copy_from_slice(&slice[0..16]);
        let type_guid = Guid(type_bytes);
        if type_guid.is_zero() {
            continue;
        }

        let mut uniq_bytes = [0u8; 16];
        uniq_bytes.copy_from_slice(&slice[16..32]);
        let unique_guid = Guid(uniq_bytes);

        let start_lba = read_le_u64(slice, 32);
        let end_lba = read_le_u64(slice, 40);
        let attributes = read_le_u64(slice, 48);
        if end_lba < start_lba {
            continue;
        }
        let sector_count = end_lba - start_lba + 1;
        let name = decode_utf16le_name(&slice[56..128]);

        out.push(PartitionEntry {
            index: (idx + 1) as u32,
            scheme: PartitionScheme::Gpt,
            kind: PartitionKind::from_gpt_guid(type_guid),
            type_guid,
            unique_guid,
            mbr_type: 0,
            bootable: (attributes & GPT_ATTR_LEGACY_BIOS_BOOTABLE) != 0,
            start_lba,
            end_lba,
            sector_count,
            attributes,
            name,
        });
    }

    Ok(out)
}

// ============================================================================
// Dual-Boot (Legacy BIOS + UEFI) GPT Formatter & Consistency Verifier
// ============================================================================

/// Patches the `boot-bios` `MbrPatchHeader` (`b"AMBR"` at offset `0x01A8`) inside an MBR sector.
///
/// Returns `true` if `b"AMBR"` magic was present and patched.
pub fn patch_mbr_ambr_header(mbr: &mut [u8; 512], stage2_lba: u64, stage2_sectors: u16) -> bool {
    if mbr[MBR_AMBR_OFFSET..MBR_AMBR_OFFSET + 4] != MBR_AMBR_MAGIC {
        return false;
    }
    mbr[MBR_AMBR_OFFSET + 4..MBR_AMBR_OFFSET + 12].copy_from_slice(&stage2_lba.to_le_bytes());
    mbr[MBR_AMBR_OFFSET + 12..MBR_AMBR_OFFSET + 14].copy_from_slice(&stage2_sectors.to_le_bytes());
    mbr[MBR_AMBR_OFFSET + 14..MBR_AMBR_OFFSET + 16].copy_from_slice(&0u16.to_le_bytes());
    true
}

/// Formats `dev` with a standards-compliant GPT + Protective MBR layout supporting BOTH
/// Legacy BIOS (`mbr.bin` + `bios_stage.bin` in BIOS Boot Partition) and UEFI (`ESP` FAT32):
///
/// - **LBA 0**: Protective MBR (`0xEE` covering disk, preserving optional up-to-440-byte `mbr.bin`
///   boot code and `AMBR` header at `0x1A8`, `0x55AA` at `0x1FE`).
/// - **LBA 1 + LBA 2..=33**: Primary GPT Header & 128 Partition Entries (valid IEEE CRC32s).
/// - **Partition 1**: **BIOS Boot Partition** (`21686148-6449-6E6F-744E-656564454649`, LBA `34..=2047`).
/// - **Partition 2**: **EFI System Partition (ESP)** (`C12A7328-F81F-11D2-BA4B-00A0C93EC93B`),
///   64 MiB starting at LBA `2048` (automatically scaled to 16 MiB / 4 MiB on test disks `< 96 MiB`).
/// - **Partition 3**: **AstralisFS Root Partition** (`ASTRALIS_ROOT_GUID`), remaining space up to Backup GPT.
/// - **Last 33 sectors**: Mirrored Backup GPT Partition Array (`N-33..=N-2`) & Backup GPT Header (`N-1`).
pub fn format_disk_gpt_dual_boot<D: BlockDevice + ?Sized>(
    dev: &mut D,
    mbr_boot_code: Option<&[u8]>,
) -> Result<DualBootLayout, BlockError> {
    if dev.is_read_only() {
        return Err(HalError::ReadOnly);
    }
    if dev.sector_size() != SECTOR_SIZE_512 {
        return Err(HalError::NotSupported);
    }

    let total_sectors = dev.sector_count();
    // Minimum geometry: BIOS boot (34..2047) + at least 64 sectors ESP + 64 sectors Root + 33 backup GPT.
    if total_sectors < GPT_ESP_START_LBA + 128 + (GPT_ENTRY_SECTORS + 1) {
        return Err(HalError::InvalidParam);
    }

    let last_lba = total_sectors - 1;
    let backup_entries_lba = total_sectors - 1 - GPT_ENTRY_SECTORS;
    let first_usable_lba = GPT_FIRST_USABLE_LBA;
    let last_usable_lba = backup_entries_lba - 1;

    // 1. Partition 1: BIOS Boot Partition (LBA 34..=2047, ~1007 KiB).
    let bios_start = first_usable_lba;
    let bios_end = GPT_BIOS_BOOT_END_LBA;

    // 2. Partition 2: EFI System Partition (starts at LBA 2048).
    let esp_start = GPT_ESP_START_LBA;
    let available_after_esp_start = last_usable_lba - esp_start + 1;
    let desired_esp_sectors = if total_sectors >= FULL_ESP_DISK_THRESHOLD_SECTORS {
        FULL_ESP_SECTORS
    } else if total_sectors >= 32 * SECTORS_PER_MIB {
        MEDIUM_ESP_SECTORS
    } else if total_sectors >= 8 * SECTORS_PER_MIB {
        SMALL_ESP_SECTORS
    } else {
        (available_after_esp_start / 2).max(16)
    };
    // Always leave at least 1/4 of remaining space (min 16 sectors) for AstralisFS Root.
    let max_esp_sectors = available_after_esp_start.saturating_sub(16);
    let esp_sectors = desired_esp_sectors.min(max_esp_sectors).max(16);
    let esp_end = esp_start + esp_sectors - 1;

    // 3. Partition 3: AstralisFS Root Partition (rest of usable disk).
    let root_start = esp_end + 1;
    let root_end = last_usable_lba;
    if root_end < root_start {
        return Err(HalError::InvalidParam);
    }

    // Deterministic, unique RFC 4122-style GUIDs derived from disk geometry (no RNG needed in `no_std`).
    let disk_guid = derive_unique_guid(0xA57A_0000, total_sectors);
    let bios_uniq = derive_unique_guid(0xA57A_0001, total_sectors ^ bios_start);
    let esp_uniq = derive_unique_guid(0xA57A_0002, total_sectors ^ esp_start);
    let root_uniq = derive_unique_guid(0xA57A_0003, total_sectors ^ root_start);

    let bios_boot = PartitionEntry {
        index: 1,
        scheme: PartitionScheme::Gpt,
        kind: PartitionKind::BiosBoot,
        type_guid: BIOS_BOOT_GUID,
        unique_guid: bios_uniq,
        mbr_type: 0,
        bootable: true,
        start_lba: bios_start,
        end_lba: bios_end,
        sector_count: bios_end - bios_start + 1,
        attributes: GPT_ATTR_LEGACY_BIOS_BOOTABLE,
        name: String::from("BIOS Boot"),
    };

    let esp = PartitionEntry {
        index: 2,
        scheme: PartitionScheme::Gpt,
        kind: PartitionKind::EfiSystem,
        type_guid: EFI_SYSTEM_GUID,
        unique_guid: esp_uniq,
        mbr_type: 0,
        bootable: false,
        start_lba: esp_start,
        end_lba: esp_end,
        sector_count: esp_end - esp_start + 1,
        attributes: 0,
        name: String::from("Astralis ESP"),
    };

    let root = PartitionEntry {
        index: 3,
        scheme: PartitionScheme::Gpt,
        kind: PartitionKind::AstralisRoot,
        type_guid: ASTRALIS_ROOT_GUID,
        unique_guid: root_uniq,
        mbr_type: 0,
        bootable: false,
        start_lba: root_start,
        end_lba: root_end,
        sector_count: root_end - root_start + 1,
        attributes: 0,
        name: String::from("Astralis Root"),
    };

    // 4. Build LBA 0 Protective MBR (preserving up to 440 bytes of `mbr.bin` + `AMBR` at 0x1A8).
    let mut mbr = [0u8; 512];
    if let Some(code) = mbr_boot_code {
        let copy_len = code.len().min(MBR_BOOT_CODE_MAX_LEN);
        mbr[..copy_len].copy_from_slice(&code[..copy_len]);
    }
    // Protective GPT partition entry #1 at `0x1BE..0x1CE`.
    let protective_sectors = (total_sectors - 1).min(u32::MAX as u64) as u32;
    let p0 = MBR_PARTITION_TABLE_OFFSET;
    mbr[p0] = 0x00; // Non-bootable per UEFI Spec Table 5-4 (`mbr.bin` boots via `AMBR` directly)
    mbr[p0 + 1] = 0x00; // Start Head
    mbr[p0 + 2] = 0x02; // Start Sector = 2 (LBA 1)
    mbr[p0 + 3] = 0x00; // Start Cylinder
    mbr[p0 + 4] = MBR_TYPE_GPT_PROTECTIVE; // 0xEE
    mbr[p0 + 5] = 0xFF; // End Head
    mbr[p0 + 6] = 0xFF; // End Sector / Cylinder high
    mbr[p0 + 7] = 0xFF; // End Cylinder
    mbr[p0 + 8..p0 + 12].copy_from_slice(&1u32.to_le_bytes());
    mbr[p0 + 12..p0 + 16].copy_from_slice(&protective_sectors.to_le_bytes());
    mbr[510] = MBR_SIGNATURE[0];
    mbr[511] = MBR_SIGNATURE[1];

    // 5. Build 128-entry GPT Partition Array (16 KiB = 32 sectors) & compute its IEEE CRC32.
    let mut entry_array = vec![0u8; (GPT_DEFAULT_ENTRY_COUNT * GPT_DEFAULT_ENTRY_SIZE) as usize];
    write_gpt_entry(&mut entry_array[0..128], &bios_boot);
    write_gpt_entry(&mut entry_array[128..256], &esp);
    write_gpt_entry(&mut entry_array[256..384], &root);
    let entries_crc = crc32(&entry_array);

    // 6. Build Primary GPT Header (LBA 1) & Mirrored Backup GPT Header (last_lba).
    let mut primary_hdr = GptHeader {
        revision: GPT_REVISION_1_0,
        header_size: GPT_HEADER_SIZE,
        header_crc32: 0,
        my_lba: 1,
        alternate_lba: last_lba,
        first_usable_lba,
        last_usable_lba,
        disk_guid,
        partition_entry_lba: 2,
        num_partition_entries: GPT_DEFAULT_ENTRY_COUNT,
        size_of_partition_entry: GPT_DEFAULT_ENTRY_SIZE,
        partition_entry_array_crc32: entries_crc,
    };
    let primary_hdr_bytes = primary_hdr.to_sector_bytes();

    let mut backup_hdr = GptHeader {
        revision: GPT_REVISION_1_0,
        header_size: GPT_HEADER_SIZE,
        header_crc32: 0,
        my_lba: last_lba,
        alternate_lba: 1,
        first_usable_lba,
        last_usable_lba,
        disk_guid,
        partition_entry_lba: backup_entries_lba,
        num_partition_entries: GPT_DEFAULT_ENTRY_COUNT,
        size_of_partition_entry: GPT_DEFAULT_ENTRY_SIZE,
        partition_entry_array_crc32: entries_crc,
    };
    let backup_hdr_bytes = backup_hdr.to_sector_bytes();

    // 7. Write Protective MBR, Primary GPT, Mirrored Backup GPT, and flush!
    dev.write_sectors(0, &mbr)?;
    dev.write_sectors(1, &primary_hdr_bytes)?;
    dev.write_sectors(2, &entry_array)?;
    dev.write_sectors(backup_entries_lba, &entry_array)?;
    dev.write_sectors(last_lba, &backup_hdr_bytes)?;
    dev.flush()?;

    Ok(DualBootLayout {
        disk_guid,
        total_sectors,
        first_usable_lba,
        last_usable_lba,
        bios_boot,
        esp,
        root,
    })
}

/// Validates that BOTH Primary (LBA 1) and Backup (`N - 1`) GPT headers AND their partition
/// entry arrays have valid IEEE 802.3 CRC32s and are mutually consistent mirrors.
pub fn verify_gpt_consistency<D: BlockDevice + ?Sized>(
    dev: &mut D,
) -> Result<(GptHeader, GptHeader), BlockError> {
    let sec_sz = dev.sector_size();
    let total_sectors = dev.sector_count();
    if sec_sz < SECTOR_SIZE_512 || total_sectors < 68 {
        return Err(HalError::InvalidParam);
    }

    let mut primary_sec = vec![0u8; sec_sz];
    let mut backup_sec = vec![0u8; sec_sz];
    dev.read_sectors(1, &mut primary_sec)?;
    dev.read_sectors(total_sectors - 1, &mut backup_sec)?;

    let primary = GptHeader::parse_and_verify(&primary_sec).ok_or(HalError::IoError)?;
    let backup = GptHeader::parse_and_verify(&backup_sec).ok_or(HalError::IoError)?;

    if primary.my_lba != 1
        || primary.alternate_lba != total_sectors - 1
        || backup.my_lba != total_sectors - 1
        || backup.alternate_lba != 1
        || primary.disk_guid != backup.disk_guid
        || primary.first_usable_lba != backup.first_usable_lba
        || primary.last_usable_lba != backup.last_usable_lba
        || primary.num_partition_entries != backup.num_partition_entries
        || primary.size_of_partition_entry != backup.size_of_partition_entry
        || primary.partition_entry_array_crc32 != backup.partition_entry_array_crc32
    {
        return Err(HalError::IoError);
    }

    let array_bytes = (primary.num_partition_entries as usize)
        * (primary.size_of_partition_entry as usize);
    let array_sectors = (array_bytes + sec_sz - 1) / sec_sz;
    let mut p_arr = vec![0u8; array_sectors * sec_sz];
    let mut b_arr = vec![0u8; array_sectors * sec_sz];
    dev.read_sectors(primary.partition_entry_lba, &mut p_arr)?;
    dev.read_sectors(backup.partition_entry_lba, &mut b_arr)?;

    if crc32(&p_arr[..array_bytes]) != primary.partition_entry_array_crc32
        || crc32(&b_arr[..array_bytes]) != backup.partition_entry_array_crc32
        || p_arr[..array_bytes] != b_arr[..array_bytes]
    {
        return Err(HalError::IoError);
    }

    Ok((primary, backup))
}

fn write_gpt_entry(dst: &mut [u8], entry: &PartitionEntry) {
    dst.fill(0);
    dst[0..16].copy_from_slice(&entry.type_guid.0);
    dst[16..32].copy_from_slice(&entry.unique_guid.0);
    dst[32..40].copy_from_slice(&entry.start_lba.to_le_bytes());
    dst[40..48].copy_from_slice(&entry.end_lba.to_le_bytes());
    dst[48..56].copy_from_slice(&entry.attributes.to_le_bytes());
    encode_utf16le_name(&entry.name, &mut dst[56..128]);
}

fn encode_utf16le_name(name: &str, dst: &mut [u8]) {
    dst.fill(0);
    let mut pos = 0usize;
    for unit in name.encode_utf16() {
        if pos + 2 > dst.len() {
            break;
        }
        let bytes = unit.to_le_bytes();
        dst[pos] = bytes[0];
        dst[pos + 1] = bytes[1];
        pos += 2;
    }
}

fn decode_utf16le_name(src: &[u8]) -> String {
    let mut units = Vec::with_capacity(src.len() / 2);
    for chunk in src.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

fn derive_unique_guid(tag: u32, seed: u64) -> Guid {
    // Mix tag and seed via SplitMix64 for distinct deterministic RFC 4122 v4-compatible GUIDs.
    let mut z = seed ^ ((tag as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let lo = z ^ (z >> 31);

    let mut z2 = lo.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z2 = (z2 ^ (z2 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z2 = (z2 ^ (z2 >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let hi = z2 ^ (z2 >> 31);

    let d1 = (lo & 0xFFFF_FFFF) as u32;
    let d2 = ((lo >> 32) & 0xFFFF) as u16;
    // RFC 4122 version 4 nibble (`0x4xxx`).
    let d3 = ((((lo >> 48) & 0x0FFF) as u16) | 0x4000) as u16;
    let mut d4 = hi.to_le_bytes();
    // RFC 4122 variant 1 (`10xxxxxx`).
    d4[0] = (d4[0] & 0x3F) | 0x80;
    Guid::from_fields(d1, d2, d3, d4)
}

#[inline]
fn read_le_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_le_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

// ============================================================================
// PartitionBlockDevice<D> & Adapter Wrappers
// ============================================================================

/// Bounds-checked partition slice wrapping any [`BlockDevice`] (`start_lba`, `sector_count`).
///
/// All LBAs are translated relative to `start_lba`, and any read/write extending past
/// `sector_count` (or overflowing `u64`) is strictly rejected with [`HalError::OutOfBounds`].
pub struct PartitionBlockDevice<D> {
    inner: D,
    start_lba: u64,
    sector_count: u64,
    name: String,
    read_only: bool,
}

impl<D: BlockDevice> PartitionBlockDevice<D> {
    /// Creates a new partition slice over `inner` covering `[start_lba, start_lba + sector_count)`.
    pub fn new(inner: D, start_lba: u64, sector_count: u64) -> Result<Self, BlockError> {
        let end = start_lba
            .checked_add(sector_count)
            .ok_or(HalError::OutOfBounds)?;
        if sector_count == 0 || end > inner.sector_count() {
            return Err(HalError::OutOfBounds);
        }
        let parent_info = inner.info();
        let read_only = inner.is_read_only();
        let name = format!("{}p@{}+{}", parent_info.name, start_lba, sector_count);
        Ok(Self {
            inner,
            start_lba,
            sector_count,
            name,
            read_only,
        })
    }

    /// Creates a partition slice directly from a parsed [`PartitionEntry`].
    pub fn from_entry(inner: D, entry: &PartitionEntry) -> Result<Self, BlockError> {
        let mut dev = Self::new(inner, entry.start_lba, entry.sector_count)?;
        if !entry.name.is_empty() {
            dev.name = entry.name.clone();
        }
        Ok(dev)
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only || self.inner.is_read_only();
        self
    }

    pub const fn start_lba(&self) -> u64 {
        self.start_lba
    }

    pub const fn partition_sectors(&self) -> u64 {
        self.sector_count
    }

    pub const fn inner(&self) -> &D {
        &self.inner
    }

    pub fn inner_mut(&mut self) -> &mut D {
        &mut self.inner
    }

    pub fn into_inner(self) -> D {
        self.inner
    }

    #[inline]
    fn translate_range(&self, lba: u64, byte_len: usize) -> Result<u64, BlockError> {
        let sec_sz = self.inner.sector_size();
        if sec_sz == 0 || byte_len % sec_sz != 0 {
            return Err(HalError::InvalidParam);
        }
        let req_sectors = (byte_len / sec_sz) as u64;
        let rel_end = lba.checked_add(req_sectors).ok_or(HalError::OutOfBounds)?;
        if rel_end > self.sector_count {
            return Err(HalError::OutOfBounds);
        }
        self.start_lba.checked_add(lba).ok_or(HalError::OutOfBounds)
    }
}

impl<D: BlockDevice> BlockDevice for PartitionBlockDevice<D> {
    fn info(&self) -> StorageDeviceInfo {
        let mut info = self.inner.info();
        info.name = self.name.clone();
        info.total_sectors = self.sector_count;
        info.read_only = self.read_only || info.read_only;
        info
    }

    fn sector_size(&self) -> usize {
        self.inner.sector_size()
    }

    fn sector_count(&self) -> u64 {
        self.sector_count
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        if buf.is_empty() {
            return Ok(());
        }
        let phys_lba = self.translate_range(lba, buf.len())?;
        self.inner.read_sectors(phys_lba, buf)
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        if self.is_read_only() {
            return Err(HalError::ReadOnly);
        }
        if buf.is_empty() {
            return Ok(());
        }
        let phys_lba = self.translate_range(lba, buf.len())?;
        self.inner.write_sectors(phys_lba, buf)
    }

    fn flush(&mut self) -> Result<(), HalError> {
        self.inner.flush()
    }

    fn is_read_only(&self) -> bool {
        self.read_only || self.inner.is_read_only()
    }
}

/// Borrowed mutable [`BlockDevice`] adapter allowing [`PartitionBlockDevice`] to slice a disk
/// temporarily without taking ownership of it.
pub struct BorrowedBlockDevice<'a, D: BlockDevice + ?Sized>(pub &'a mut D);

impl<D: BlockDevice + ?Sized> BlockDevice for BorrowedBlockDevice<'_, D> {
    fn info(&self) -> StorageDeviceInfo {
        self.0.info()
    }
    fn sector_size(&self) -> usize {
        self.0.sector_size()
    }
    fn sector_count(&self) -> u64 {
        self.0.sector_count()
    }
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        self.0.read_sectors(lba, buf)
    }
    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        self.0.write_sectors(lba, buf)
    }
    fn flush(&mut self) -> Result<(), HalError> {
        self.0.flush()
    }
    fn is_read_only(&self) -> bool {
        self.0.is_read_only()
    }
}

/// Owned trait-object [`BlockDevice`] wrapper compatible with [`PartitionBlockDevice`].
pub struct BoxedBlockDevice(pub Box<dyn BlockDevice>);

impl BlockDevice for BoxedBlockDevice {
    fn info(&self) -> StorageDeviceInfo {
        self.0.info()
    }
    fn sector_size(&self) -> usize {
        self.0.sector_size()
    }
    fn sector_count(&self) -> u64 {
        self.0.sector_count()
    }
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        self.0.read_sectors(lba, buf)
    }
    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        self.0.write_sectors(lba, buf)
    }
    fn flush(&mut self) -> Result<(), HalError> {
        self.0.flush()
    }
    fn is_read_only(&self) -> bool {
        self.0.is_read_only()
    }
}
