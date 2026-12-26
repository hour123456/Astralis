//! Hybrid Dual-Boot (Legacy BIOS + UEFI) ISO-9660 + El Torito Builder, ISO-9660 LBA Resolver,
//! and Post-ISO In-Place `ASTB` Header Patcher.
//!
//! Layout of the generated ISO staging tree:
//! - `/BOOT/BIOS/BIOS_ISO.BIN` (32 KiB zero-padded `bios_stage.bin`, patched in-place after `xorriso`)
//! - `/BOOT/EFI/EFIBOOT.IMG` (36+ MiB FATGEN103 FAT32 UEFI System Partition image)
//! - `/EFI/BOOT/BOOTX64.EFI`
//! - `/ASTRALIS/BOOT.CFG`
//! - `/ASTRALIS/KERNEL.ELF`
//! - `/ASTRALIS/INITRD.IMG` (`ASTRINIT` archive with font, bootloader payloads, signed v1.0.1 `.aupd`, `/etc/*`)
//! - `/ASTRALIS/PAYLOAD/BOOTX64.EFI`, `MBR.BIN`, `BIOS_STAGE.BIN`
//! - `/ASTRALIS/UPDATES/ASTRALIS_1_0_1.AUPD` & `/ASTRALIS/UPDATES/astralis-1.0.1.aupd`
//! - `/README.TXT`

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use astralis_abi::{BootMode, Elf64File, SLOT_A};
use astralis_fs::fat32::Fat32Bpb;
use astralis_updater::sha::{to_hex_lower, Sha256};

use crate::esp::{build_efiboot_img, default_live_boot_cfg, EspInputs, DEFAULT_ESP_SIZE_MIB};
use crate::initrd::{InitrdBuilder, InitrdReader};
use crate::sample_update::{
    generate_sample_update, SAMPLE_UPDATE_INITRD_PATH, SAMPLE_UPDATE_ISO_FILENAME,
    SAMPLE_UPDATE_ISO_FILENAME_UPPER,
};

// ============================================================================
// Legacy BIOS `ASTB` & `AMBR` Binary Offsets (matches `crates/boot-bios/src/header.rs`)
// ============================================================================

/// Magic bytes identifying `BiosBootHeader` at file offset `0x0008` in `bios_stage.bin`.
pub const BIOS_BOOT_HEADER_MAGIC: [u8; 4] = *b"ASTB";
/// Expected `BiosBootHeader::version` value.
pub const BIOS_BOOT_HEADER_VERSION: u16 = 1;
/// File offset of `BiosBootHeader` inside `bios_stage.bin` / `BIOS_ISO.BIN`.
pub const BIOS_BOOT_HEADER_OFFSET: usize = 0x0008;
/// Exact byte size of `BiosBootHeader` (`0x0008..0x0044`).
pub const BIOS_BOOT_HEADER_SIZE: usize = 60;

/// Sentinel value for `pending_slot` indicating no staged update is pending.
pub const PENDING_SLOT_NONE: u8 = 0xFF;
/// El Torito CD/DVD sector size in bytes.
pub const SECTOR_SIZE_ISO: u16 = 2048;

/// Exact byte offsets inside `bios_stage.bin` matching `crates/boot-bios/src/header.rs`.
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

/// Maximum allowed raw size of `bios_stage.bin` (matches `bios_stage.ld` 32 KiB limit).
pub const BIOS_STAGE_MAX_BYTES: usize = 32 * 1024;
/// Minimum padded size of `BIOS_ISO.BIN` (32 KiB = 16 x 2048B ISO sectors = 64 x 512B virtual sectors).
pub const BIOS_ISO_MIN_BYTES: usize = 32 * 1024;

/// `mbr.bin` validation constants (matching `crates/boot-bios/src/header.rs`).
pub const MBR_EXPECTED_BYTES: usize = 512;
pub const MBR_PATCH_OFFSET: usize = 0x01A8;
pub const MBR_PATCH_MAGIC: [u8; 4] = *b"AMBR";
pub const MBR_SIGNATURE_OFFSET: usize = 0x01FE;

/// Standard ISO-9660 logical sector size in bytes.
pub const ISO_SECTOR_SIZE: usize = 2048;

/// Default ISO-9660 Volume ID.
pub const ISO_VOLUME_ID: &str = "ASTRALIS_OS";

/// Canonical `/etc/os-release` contents embedded in `INITRD.IMG`.
pub const OS_RELEASE_TEXT: &str = "\
NAME=\"Astralis OS\"\n\
PRETTY_NAME=\"Astralis OS 1.0 (Aero)\"\n\
ID=astralis\n\
VERSION=\"1.0.0\"\n\
VERSION_ID=\"1.0.0\"\n\
HOME_URL=\"https://astralis.os\"\n\
ANSI_COLOR=\"0;36\"\n";

/// Canonical `/etc/version.txt` contents embedded in `INITRD.IMG`.
pub const VERSION_TXT: &str = "1.0.0\n";

/// Canonical bilingual `/README.TXT` placed at the root of the ISO.
pub const ISO_README_TXT: &str = "\
========================================================================\r\n\
  Astralis OS 1.0.0 (x86_64) — Hybrid Dual-Boot Live & Install Media\r\n\
========================================================================\r\n\
\r\n\
[한국어]\r\n\
Astralis OS는 100% 순수 Rust로 작성된 x86_64 운영체제입니다.\r\n\
이 ISO 이미지는 UEFI(64-bit)와 Legacy BIOS 부팅을 모두 지원합니다.\r\n\
\r\n\
주요 디렉터리 구조:\r\n\
  /EFI/BOOT/BOOTX64.EFI        - UEFI 부트로더\r\n\
  /BOOT/EFI/EFIBOOT.IMG        - UEFI El Torito FAT32 ESP 이미지\r\n\
  /BOOT/BIOS/BIOS_ISO.BIN      - Legacy BIOS El Torito 부트로더\r\n\
  /ASTRALIS/KERNEL.ELF         - Astralis OS 64-bit 커널\r\n\
  /ASTRALIS/INITRD.IMG         - ASTRINIT 초기 램디스크 (폰트/페이로드/업데이트)\r\n\
  /ASTRALIS/UPDATES/           - Ed25519 서명된 오프라인 테스트 업데이트(.aupd)\r\n\
\r\n\
[English]\r\n\
Astralis OS is a 100% pure Rust x86_64 operating system.\r\n\
This hybrid ISO-9660 image supports both UEFI (x86_64) and Legacy BIOS boot.\r\n\
";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

// ============================================================================
// ASTB Header Patching
// ============================================================================

/// Parameters written into `BiosBootHeader` (`0x0008..0x0044`) inside `BIOS_ISO.BIN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AstbPatchParams {
    pub sector_size: u16,
    pub boot_mode: BootMode,
    pub active_slot: u8,
    pub pending_slot: u8,
    pub boot_attempts: u8,
    pub slot_a_kernel_lba: u64,
    pub slot_a_kernel_bytes: u32,
    pub slot_a_initrd_lba: u64,
    pub slot_a_initrd_bytes: u32,
}

impl AstbPatchParams {
    /// Creates standard Live Installer El Torito ISO patch parameters (`sector_size = 2048`).
    pub const fn for_live_iso(
        kernel_lba: u64,
        kernel_bytes: u32,
        initrd_lba: u64,
        initrd_bytes: u32,
    ) -> Self {
        Self {
            sector_size: SECTOR_SIZE_ISO,
            boot_mode: BootMode::LiveInstaller,
            active_slot: SLOT_A,
            pending_slot: PENDING_SLOT_NONE,
            boot_attempts: 0,
            slot_a_kernel_lba: kernel_lba,
            slot_a_kernel_bytes: kernel_bytes,
            slot_a_initrd_lba: initrd_lba,
            slot_a_initrd_bytes: initrd_bytes,
        }
    }
}

/// Decoded snapshot of an on-disk `BiosBootHeader` for verification and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedAstbHeader {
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

/// Decodes a `BiosBootHeader` from offset `0x0008` in `stage_buf`.
pub fn decode_astb_header(stage_buf: &[u8]) -> Result<DecodedAstbHeader, String> {
    let min_len = BIOS_BOOT_HEADER_OFFSET + BIOS_BOOT_HEADER_SIZE;
    if stage_buf.len() < min_len {
        return Err(format!(
            "BIOS stage buffer too short ({} bytes, need >= {min_len})",
            stage_buf.len()
        ));
    }
    let magic: [u8; 4] = stage_buf[OFF_MAGIC..OFF_MAGIC + 4].try_into().unwrap();
    if magic != BIOS_BOOT_HEADER_MAGIC {
        return Err(format!(
            "missing ASTB magic at offset {OFF_MAGIC:#x} (found {:02X?})",
            magic
        ));
    }
    let version = u16::from_le_bytes(stage_buf[OFF_VERSION..OFF_VERSION + 2].try_into().unwrap());
    if version != BIOS_BOOT_HEADER_VERSION {
        return Err(format!(
            "unsupported ASTB header version {version} (expected {BIOS_BOOT_HEADER_VERSION})"
        ));
    }

    Ok(DecodedAstbHeader {
        magic,
        version,
        sector_size: u16::from_le_bytes(
            stage_buf[OFF_SECTOR_SIZE..OFF_SECTOR_SIZE + 2]
                .try_into()
                .unwrap(),
        ),
        boot_mode: stage_buf[OFF_BOOT_MODE],
        active_slot: stage_buf[OFF_ACTIVE_SLOT],
        pending_slot: stage_buf[OFF_PENDING_SLOT],
        boot_attempts: stage_buf[OFF_BOOT_ATTEMPTS],
        slot_a_kernel_lba: u64::from_le_bytes(
            stage_buf[OFF_SLOT_A_KERNEL_LBA..OFF_SLOT_A_KERNEL_LBA + 8]
                .try_into()
                .unwrap(),
        ),
        slot_a_kernel_bytes: u32::from_le_bytes(
            stage_buf[OFF_SLOT_A_KERNEL_BYTES..OFF_SLOT_A_KERNEL_BYTES + 4]
                .try_into()
                .unwrap(),
        ),
        slot_a_initrd_lba: u64::from_le_bytes(
            stage_buf[OFF_SLOT_A_INITRD_LBA..OFF_SLOT_A_INITRD_LBA + 8]
                .try_into()
                .unwrap(),
        ),
        slot_a_initrd_bytes: u32::from_le_bytes(
            stage_buf[OFF_SLOT_A_INITRD_BYTES..OFF_SLOT_A_INITRD_BYTES + 4]
                .try_into()
                .unwrap(),
        ),
        slot_b_kernel_lba: u64::from_le_bytes(
            stage_buf[OFF_SLOT_B_KERNEL_LBA..OFF_SLOT_B_KERNEL_LBA + 8]
                .try_into()
                .unwrap(),
        ),
        slot_b_kernel_bytes: u32::from_le_bytes(
            stage_buf[OFF_SLOT_B_KERNEL_BYTES..OFF_SLOT_B_KERNEL_BYTES + 4]
                .try_into()
                .unwrap(),
        ),
        slot_b_initrd_lba: u64::from_le_bytes(
            stage_buf[OFF_SLOT_B_INITRD_LBA..OFF_SLOT_B_INITRD_LBA + 8]
                .try_into()
                .unwrap(),
        ),
        slot_b_initrd_bytes: u32::from_le_bytes(
            stage_buf[OFF_SLOT_B_INITRD_BYTES..OFF_SLOT_B_INITRD_BYTES + 4]
                .try_into()
                .unwrap(),
        ),
    })
}

/// Patches a raw `bios_stage.bin` / `BIOS_ISO.BIN` buffer in-place at the exact
/// `BiosBootHeader` byte offsets defined in `crates/boot-bios/src/header.rs`.
pub fn patch_astb_header_slice(
    stage_buf: &mut [u8],
    params: &AstbPatchParams,
) -> Result<DecodedAstbHeader, String> {
    // Validate magic + version first.
    let _ = decode_astb_header(stage_buf)?;

    stage_buf[OFF_SECTOR_SIZE..OFF_SECTOR_SIZE + 2]
        .copy_from_slice(&params.sector_size.to_le_bytes());
    stage_buf[OFF_BOOT_MODE] = params.boot_mode as u8;
    stage_buf[OFF_ACTIVE_SLOT] = params.active_slot;
    stage_buf[OFF_PENDING_SLOT] = params.pending_slot;
    stage_buf[OFF_BOOT_ATTEMPTS] = params.boot_attempts;

    stage_buf[OFF_SLOT_A_KERNEL_LBA..OFF_SLOT_A_KERNEL_LBA + 8]
        .copy_from_slice(&params.slot_a_kernel_lba.to_le_bytes());
    stage_buf[OFF_SLOT_A_KERNEL_BYTES..OFF_SLOT_A_KERNEL_BYTES + 4]
        .copy_from_slice(&params.slot_a_kernel_bytes.to_le_bytes());
    stage_buf[OFF_SLOT_A_INITRD_LBA..OFF_SLOT_A_INITRD_LBA + 8]
        .copy_from_slice(&params.slot_a_initrd_lba.to_le_bytes());
    stage_buf[OFF_SLOT_A_INITRD_BYTES..OFF_SLOT_A_INITRD_BYTES + 4]
        .copy_from_slice(&params.slot_a_initrd_bytes.to_le_bytes());

    // Clear Slot B fields cleanly on live ISO media.
    stage_buf[OFF_SLOT_B_KERNEL_LBA..OFF_SLOT_B_KERNEL_LBA + 8].fill(0);
    stage_buf[OFF_SLOT_B_KERNEL_BYTES..OFF_SLOT_B_KERNEL_BYTES + 4].fill(0);
    stage_buf[OFF_SLOT_B_INITRD_LBA..OFF_SLOT_B_INITRD_LBA + 8].fill(0);
    stage_buf[OFF_SLOT_B_INITRD_BYTES..OFF_SLOT_B_INITRD_BYTES + 4].fill(0);

    decode_astb_header(stage_buf)
}

/// Validates raw `bios_stage.bin` and zero-pads it to a 2048-byte multiple (`>= 32 KiB`)
/// suitable for El Torito No-Emulation BIOS boot (`-boot-load-size 64`).
pub fn prepare_bios_iso_image(bios_stage: &[u8]) -> Result<Vec<u8>, String> {
    let _ = decode_astb_header(bios_stage)?;
    if bios_stage.len() > BIOS_STAGE_MAX_BYTES {
        return Err(format!(
            "bios_stage.bin exceeds 32 KiB limit ({} bytes > {BIOS_STAGE_MAX_BYTES})",
            bios_stage.len()
        ));
    }

    let aligned = ((bios_stage.len() + ISO_SECTOR_SIZE - 1) / ISO_SECTOR_SIZE) * ISO_SECTOR_SIZE;
    let target_len = aligned.max(BIOS_ISO_MIN_BYTES);
    let mut padded = vec![0u8; target_len];
    padded[..bios_stage.len()].copy_from_slice(bios_stage);
    Ok(padded)
}

// ============================================================================
// ISO-9660 + Rock Ridge Extent LBA Resolver
// ============================================================================

/// Resolved physical location of a contiguous file inside an ISO-9660 image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoFileExtent {
    /// Starting 2048-byte logical block address inside the `.iso`.
    pub lba: u64,
    /// Exact byte length of the file recorded in its ISO-9660 directory record.
    pub size: u32,
}

impl IsoFileExtent {
    /// Byte offset from start of the `.iso` file (`lba * 2048`).
    pub const fn byte_offset(self) -> u64 {
        self.lba * (ISO_SECTOR_SIZE as u64)
    }
}

#[derive(Debug, Clone)]
struct IsoDirEntry {
    name: String,
    is_dir: bool,
    extent_lba: u32,
    data_len: u32,
    is_multi_extent: bool,
}

fn read_exact_at<R: Read + Seek>(reader: &mut R, byte_offset: u64, buf: &mut [u8]) -> Result<(), String> {
    reader
        .seek(SeekFrom::Start(byte_offset))
        .map_err(|e| format!("ISO seek to {byte_offset:#x} failed: {e}"))?;
    reader
        .read_exact(buf)
        .map_err(|e| format!("ISO read of {} bytes at {byte_offset:#x} failed: {e}", buf.len()))
}

fn normalize_iso_identifier(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let without_ver = match s.rfind(';') {
        Some(pos) => &s[..pos],
        None => &s,
    };
    without_ver
        .strip_suffix('.')
        .unwrap_or(without_ver)
        .to_string()
}

fn parse_rock_ridge_nm<R: Read + Seek>(
    reader: &mut R,
    logical_block_size: usize,
    initial_su: &[u8],
) -> Result<Option<String>, String> {
    let mut nm_bytes = Vec::new();
    let mut found_nm = false;
    let mut current_buf = initial_su.to_vec();
    let mut ce_hops = 0usize;

    loop {
        let mut next_ce: Option<(u32, u32, u32)> = None;
        let mut pos = 0usize;
        while pos + 4 <= current_buf.len() {
            let sig = [current_buf[pos], current_buf[pos + 1]];
            let entry_len = current_buf[pos + 2] as usize;
            if entry_len < 4 || pos + entry_len > current_buf.len() {
                break;
            }
            let body = &current_buf[pos..pos + entry_len];
            match &sig {
                b"NM" => {
                    if entry_len >= 5 && (body[4] & 0x06) == 0 {
                        found_nm = true;
                        nm_bytes.extend_from_slice(&body[5..entry_len]);
                    }
                }
                b"CE" => {
                    if entry_len >= 28 {
                        let ce_block = u32::from_le_bytes(body[4..8].try_into().unwrap());
                        let ce_off = u32::from_le_bytes(body[12..16].try_into().unwrap());
                        let ce_len = u32::from_le_bytes(body[20..24].try_into().unwrap());
                        if ce_len > 0 && ce_len <= 65_536 {
                            next_ce = Some((ce_block, ce_off, ce_len));
                        }
                    }
                }
                b"ST" => {
                    next_ce = None;
                    break;
                }
                _ => {}
            }
            pos += entry_len;
        }

        if let Some((ce_block, ce_off, ce_len)) = next_ce {
            if ce_hops >= 16 {
                break;
            }
            ce_hops += 1;
            let byte_off = (ce_block as u64) * (logical_block_size as u64) + (ce_off as u64);
            let mut buf = vec![0u8; ce_len as usize];
            read_exact_at(reader, byte_off, &mut buf)?;
            current_buf = buf;
        } else {
            break;
        }
    }

    if found_nm && !nm_bytes.is_empty() {
        Ok(Some(String::from_utf8_lossy(&nm_bytes).into_owned()))
    } else {
        Ok(None)
    }
}

fn read_iso_directory<R: Read + Seek>(
    reader: &mut R,
    logical_block_size: usize,
    susp_skip: usize,
    dir_lba: u32,
    dir_len: u32,
) -> Result<Vec<IsoDirEntry>, String> {
    let mut raw = vec![0u8; dir_len as usize];
    read_exact_at(
        reader,
        (dir_lba as u64) * (logical_block_size as u64),
        &mut raw,
    )?;

    let mut entries = Vec::new();
    let mut block_base = 0usize;
    while block_base < raw.len() {
        let block_end = (block_base + logical_block_size).min(raw.len());
        let mut pos = block_base;
        while pos < block_end {
            let rec_len = raw[pos] as usize;
            if rec_len == 0 {
                break;
            }
            if rec_len < 33 || pos + rec_len > block_end {
                return Err("corrupted ISO-9660 directory record length".to_string());
            }
            let rec = &raw[pos..pos + rec_len];
            pos += rec_len;

            let ext_attr = rec[1] as u32;
            let extent_lba = u32::from_le_bytes(rec[2..6].try_into().unwrap()).saturating_add(ext_attr);
            let data_len = u32::from_le_bytes(rec[10..14].try_into().unwrap());
            let flags = rec[25];
            let id_len = rec[32] as usize;
            if 33 + id_len > rec_len {
                return Err("corrupted ISO-9660 file identifier length".to_string());
            }
            let file_id = &rec[33..33 + id_len];
            if file_id == [0x00] || file_id == [0x01] {
                continue;
            }

            let su_start = 33 + id_len + usize::from(id_len % 2 == 0);
            let su_eff = su_start.saturating_add(susp_skip);
            let rr_name = if su_eff < rec_len {
                parse_rock_ridge_nm(reader, logical_block_size, &rec[su_eff..rec_len])?
            } else {
                None
            };
            let name = rr_name.unwrap_or_else(|| normalize_iso_identifier(file_id));

            entries.push(IsoDirEntry {
                name,
                is_dir: (flags & 0x02) != 0,
                extent_lba,
                data_len,
                is_multi_extent: (flags & 0x80) != 0,
            });
        }
        block_base += logical_block_size;
    }

    Ok(entries)
}

/// Resolves the exact 2048-byte sector LBA and byte length of `path` inside an ISO-9660 image.
pub fn find_iso_file_extent<R: Read + Seek>(
    reader: &mut R,
    path: &str,
) -> Result<IsoFileExtent, String> {
    let mut pvd: Option<[u8; ISO_SECTOR_SIZE]> = None;
    for idx in 0u64..64 {
        let mut sec = [0u8; ISO_SECTOR_SIZE];
        read_exact_at(reader, (16 + idx) * (ISO_SECTOR_SIZE as u64), &mut sec)?;
        if &sec[1..6] != b"CD001" || sec[6] != 1 {
            return Err("invalid ISO-9660 CD001 volume descriptor signature".to_string());
        }
        match sec[0] {
            1 => {
                pvd = Some(sec);
                break;
            }
            255 => break,
            _ => {}
        }
    }
    let pvd = pvd.ok_or_else(|| "ISO-9660 Primary Volume Descriptor not found".to_string())?;

    let logical_block_size = u16::from_le_bytes(pvd[128..130].try_into().unwrap()) as usize;
    if logical_block_size != ISO_SECTOR_SIZE {
        return Err(format!(
            "unsupported ISO-9660 logical block size {logical_block_size} (expected {ISO_SECTOR_SIZE})"
        ));
    }

    let root_rec = &pvd[156..190];
    let root_ext_attr = root_rec[1] as u32;
    let mut cur_lba = u32::from_le_bytes(root_rec[2..6].try_into().unwrap()).saturating_add(root_ext_attr);
    let mut cur_len = u32::from_le_bytes(root_rec[10..14].try_into().unwrap());

    // Detect optional SUSP SP skip offset from root "." directory record.
    let mut root_blk = vec![0u8; logical_block_size];
    read_exact_at(
        reader,
        (cur_lba as u64) * (logical_block_size as u64),
        &mut root_blk,
    )?;
    let mut susp_skip = 0usize;
    let dot_rec_len = root_blk[0] as usize;
    if dot_rec_len >= 34 && dot_rec_len <= logical_block_size {
        let id_len = root_blk[32] as usize;
        let su_start = 33 + id_len + usize::from(id_len % 2 == 0);
        if su_start + 7 <= dot_rec_len {
            let su = &root_blk[su_start..dot_rec_len];
            if &su[0..2] == b"SP" && su[2] >= 7 && su[4] == 0xBE && su[5] == 0xEF {
                susp_skip = su[6] as usize;
            }
        }
    }

    let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    if comps.is_empty() {
        return Err(format!("cannot resolve root directory '{path}' as a file"));
    }

    for (idx, comp) in comps.iter().enumerate() {
        let entries = read_iso_directory(reader, logical_block_size, susp_skip, cur_lba, cur_len)?;
        let found = entries
            .iter()
            .find(|e| e.name == *comp)
            .or_else(|| entries.iter().find(|e| e.name.eq_ignore_ascii_case(comp)))
            .ok_or_else(|| format!("ISO path '{path}' missing component '{comp}'"))?;

        if idx + 1 == comps.len() {
            if found.is_dir {
                return Err(format!("ISO path '{path}' is a directory, expected a file"));
            }
            if found.is_multi_extent {
                return Err(format!(
                    "ISO file '{path}' is multi-extent; contiguous extent required for BIOS boot"
                ));
            }
            return Ok(IsoFileExtent {
                lba: found.extent_lba as u64,
                size: found.data_len,
            });
        }

        if !found.is_dir {
            return Err(format!("ISO component '{comp}' in '{path}' is not a directory"));
        }
        cur_lba = found.extent_lba;
        cur_len = found.data_len;
    }

    Err(format!("failed to resolve ISO path '{path}'"))
}

/// Summary of post-ISO in-place `ASTB` patching and resolved 2048-byte ISO LBAs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchedIsoLocations {
    pub bios_iso: IsoFileExtent,
    pub efiboot_img: IsoFileExtent,
    pub kernel_elf: IsoFileExtent,
    pub initrd_img: IsoFileExtent,
    pub astb_header: DecodedAstbHeader,
}

/// Resolves `/BOOT/BIOS/BIOS_ISO.BIN`, `/BOOT/EFI/EFIBOOT.IMG`, `/ASTRALIS/KERNEL.ELF`, and
/// `/ASTRALIS/INITRD.IMG` LBAs inside `iso_path` and patches the `ASTB` header in-place.
pub fn patch_iso_astb_in_place(
    iso_path: &Path,
    expected_kernel_len: u32,
    expected_initrd_len: u32,
) -> Result<PatchedIsoLocations, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(iso_path)
        .map_err(|e| format!("failed to open ISO '{}' for ASTB patching: {e}", iso_path.display()))?;

    let bios_iso = find_iso_file_extent(&mut file, "/BOOT/BIOS/BIOS_ISO.BIN")?;
    let efiboot_img = find_iso_file_extent(&mut file, "/BOOT/EFI/EFIBOOT.IMG")?;
    let kernel_elf = find_iso_file_extent(&mut file, "/ASTRALIS/KERNEL.ELF")?;
    let initrd_img = find_iso_file_extent(&mut file, "/ASTRALIS/INITRD.IMG")?;

    if kernel_elf.size != expected_kernel_len {
        return Err(format!(
            "ISO /ASTRALIS/KERNEL.ELF size mismatch: ISO has {} bytes, expected {expected_kernel_len}",
            kernel_elf.size
        ));
    }
    if initrd_img.size != expected_initrd_len {
        return Err(format!(
            "ISO /ASTRALIS/INITRD.IMG size mismatch: ISO has {} bytes, expected {expected_initrd_len}",
            initrd_img.size
        ));
    }

    let bios_byte_off = bios_iso.byte_offset();
    let mut sector_buf = [0u8; ISO_SECTOR_SIZE];
    read_exact_at(&mut file, bios_byte_off, &mut sector_buf)?;

    let params = AstbPatchParams::for_live_iso(
        kernel_elf.lba,
        kernel_elf.size,
        initrd_img.lba,
        initrd_img.size,
    );
    let patched = patch_astb_header_slice(&mut sector_buf, &params)?;

    file.seek(SeekFrom::Start(bios_byte_off))
        .map_err(|e| format!("failed to seek to BIOS_ISO.BIN at {bios_byte_off:#x}: {e}"))?;
    file.write_all(&sector_buf)
        .map_err(|e| format!("failed to write patched ASTB header into ISO: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("failed to sync patched ISO to disk: {e}"))?;

    // Read-back verification from disk.
    let mut verify_buf = [0u8; ISO_SECTOR_SIZE];
    read_exact_at(&mut file, bios_byte_off, &mut verify_buf)?;
    let verified = decode_astb_header(&verify_buf)?;
    if verified != patched {
        return Err("post-write ASTB header read-back verification mismatch".to_string());
    }

    Ok(PatchedIsoLocations {
        bios_iso,
        efiboot_img,
        kernel_elf,
        initrd_img,
        astb_header: verified,
    })
}

// ============================================================================
// End-to-End Hybrid ISO Builder
// ============================================================================

/// Configuration for building an Astralis hybrid BIOS+UEFI `.iso`.
#[derive(Debug, Clone)]
pub struct IsoBuildConfig {
    pub uefi_efi_path: PathBuf,
    pub mbr_bin_path: PathBuf,
    pub bios_stage_path: PathBuf,
    pub kernel_elf_path: PathBuf,
    pub font_afnt_path: PathBuf,
    pub out_iso_path: PathBuf,
}

/// Complete build report returned by [`build_hybrid_iso`].
#[derive(Debug, Clone)]
pub struct IsoBuildSummary {
    pub out_iso_path: PathBuf,
    pub iso_size_bytes: u64,
    pub iso_sha256_hex: String,
    pub bios_iso_size_bytes: usize,
    pub bios_load_size_512: usize,
    pub esp_size_bytes: usize,
    pub esp_bpb: Fat32Bpb,
    pub initrd_size_bytes: usize,
    pub initrd_entries: Vec<(String, u64)>,
    pub update_bundle_size_bytes: usize,
    pub update_bundle_sha256_hex: String,
    pub locations: PatchedIsoLocations,
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path)
            .map_err(|e| format!("failed to create staging dir '{}': {e}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn read_input_file(label: &str, path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("failed to read {label} at '{}': {e}", path.display()))
}

fn write_staged_file(root: &Path, rel: &str, data: &[u8]) -> Result<(), String> {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir '{}': {e}", parent.display()))?;
    }
    fs::write(&full, data).map_err(|e| format!("failed to write '{}': {e}", full.display()))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("failed to open '{}' for SHA-256: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed to read '{}' for SHA-256: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(to_hex_lower(&hasher.finalize()))
}

/// Validates inputs, builds `v1.0.1` `.aupd`, `INITRD.IMG`, and `EFIBOOT.IMG`, invokes `xorriso`,
/// and patches the Legacy BIOS `ASTB` header in-place inside the generated `.iso`.
pub fn build_hybrid_iso(config: &IsoBuildConfig) -> Result<IsoBuildSummary, String> {
    // 1. Load & validate all binary inputs.
    let bootx64_efi = read_input_file("BOOTX64.EFI", &config.uefi_efi_path)?;
    if bootx64_efi.len() < 2 || &bootx64_efi[0..2] != b"MZ" {
        return Err(format!(
            "BOOTX64.EFI at '{}' does not start with PE 'MZ' signature",
            config.uefi_efi_path.display()
        ));
    }

    let mbr_bin = read_input_file("mbr.bin", &config.mbr_bin_path)?;
    if mbr_bin.len() != MBR_EXPECTED_BYTES {
        return Err(format!(
            "mbr.bin at '{}' must be exactly {MBR_EXPECTED_BYTES} bytes (got {})",
            config.mbr_bin_path.display(),
            mbr_bin.len()
        ));
    }
    if mbr_bin[MBR_SIGNATURE_OFFSET] != 0x55 || mbr_bin[MBR_SIGNATURE_OFFSET + 1] != 0xAA {
        return Err(format!(
            "mbr.bin at '{}' is missing 0x55AA boot signature",
            config.mbr_bin_path.display()
        ));
    }
    if mbr_bin[MBR_PATCH_OFFSET..MBR_PATCH_OFFSET + 4] != MBR_PATCH_MAGIC {
        return Err(format!(
            "mbr.bin at '{}' is missing 'AMBR' patch magic at offset {MBR_PATCH_OFFSET:#x}",
            config.mbr_bin_path.display()
        ));
    }

    let bios_stage_bin = read_input_file("bios_stage.bin", &config.bios_stage_path)?;
    let bios_iso_bin = prepare_bios_iso_image(&bios_stage_bin)?;
    let bios_load_size_512 = bios_iso_bin.len().div_ceil(512);

    let kernel_elf = read_input_file("KERNEL.ELF", &config.kernel_elf_path)?;
    Elf64File::parse(&kernel_elf).map_err(|e| {
        format!(
            "KERNEL.ELF at '{}' is not a valid x86_64 ELF64 binary: {e}",
            config.kernel_elf_path.display()
        )
    })?;

    let font_afnt = read_input_file("astralis_font.afnt", &config.font_afnt_path)?;
    if font_afnt.is_empty() {
        return Err(format!(
            "font asset at '{}' is empty",
            config.font_afnt_path.display()
        ));
    }

    // 2. Generate cryptographically signed v1.0.1 .aupd sample update bundle.
    let sample_update = generate_sample_update(&kernel_elf)?;

    // 3. Assemble ASTRINIT INITRD.IMG.
    let mut initrd_builder = InitrdBuilder::new();
    initrd_builder
        .add_file("astralis_font.afnt", font_afnt)
        .and_then(|b| b.add_file("payload/BOOTX64.EFI", bootx64_efi.clone()))
        .and_then(|b| b.add_file("payload/mbr.bin", mbr_bin.clone()))
        .and_then(|b| b.add_file("payload/bios_stage.bin", bios_stage_bin.clone()))
        .and_then(|b| b.add_file(SAMPLE_UPDATE_INITRD_PATH, sample_update.bytes.clone()))
        .and_then(|b| b.add_file("etc/os-release", OS_RELEASE_TEXT.as_bytes().to_vec()))
        .and_then(|b| b.add_file("etc/version.txt", VERSION_TXT.as_bytes().to_vec()))
        .map_err(|e| format!("failed to add file to INITRD.IMG: {e}"))?;

    let initrd_img = initrd_builder
        .build()
        .map_err(|e| format!("failed to build INITRD.IMG: {e}"))?;

    // Verify INITRD.IMG immediately with InitrdReader.
    let parsed_initrd = InitrdReader::parse(&initrd_img)
        .map_err(|e| format!("generated INITRD.IMG failed self-check: {e}"))?;
    let initrd_entries: Vec<(String, u64)> = parsed_initrd
        .entries()
        .iter()
        .map(|e| (e.name.clone(), e.size))
        .collect();

    // 4. Generate UEFI-compliant FAT32 EFIBOOT.IMG.
    let boot_cfg = default_live_boot_cfg();
    let boot_cfg_text = boot_cfg.serialize();
    let esp_image = build_efiboot_img(&EspInputs {
        bootx64_efi: &bootx64_efi,
        kernel_elf: &kernel_elf,
        initrd_img: &initrd_img,
        boot_cfg: &boot_cfg,
        min_size_mib: DEFAULT_ESP_SIZE_MIB,
    })?;

    // 5. Stage ISO-9660 directory tree.
    let staging = TempDirGuard::create("astralis-mkiso-stage")?;
    let root = staging.path();

    write_staged_file(root, "BOOT/BIOS/BIOS_ISO.BIN", &bios_iso_bin)?;
    write_staged_file(root, "BOOT/EFI/EFIBOOT.IMG", &esp_image.bytes)?;
    write_staged_file(root, "EFI/BOOT/BOOTX64.EFI", &bootx64_efi)?;
    write_staged_file(root, "ASTRALIS/BOOT.CFG", boot_cfg_text.as_bytes())?;
    write_staged_file(root, "ASTRALIS/KERNEL.ELF", &kernel_elf)?;
    write_staged_file(root, "ASTRALIS/INITRD.IMG", &initrd_img)?;
    write_staged_file(root, "ASTRALIS/PAYLOAD/BOOTX64.EFI", &bootx64_efi)?;
    write_staged_file(root, "ASTRALIS/PAYLOAD/MBR.BIN", &mbr_bin)?;
    write_staged_file(root, "ASTRALIS/PAYLOAD/BIOS_STAGE.BIN", &bios_stage_bin)?;
    write_staged_file(
        root,
        &format!("ASTRALIS/UPDATES/{SAMPLE_UPDATE_ISO_FILENAME_UPPER}"),
        &sample_update.bytes,
    )?;
    write_staged_file(
        root,
        &format!("ASTRALIS/UPDATES/{SAMPLE_UPDATE_ISO_FILENAME}"),
        &sample_update.bytes,
    )?;
    write_staged_file(root, "README.TXT", ISO_README_TXT.as_bytes())?;

    // 6. Prepare output path & invoke xorriso.
    if let Some(parent) = config.out_iso_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create output dir '{}': {e}", parent.display()))?;
        }
    }
    if config.out_iso_path.exists() {
        fs::remove_file(&config.out_iso_path).map_err(|e| {
            format!(
                "failed to replace existing ISO '{}': {e}",
                config.out_iso_path.display()
            )
        })?;
    }

    let load_size_arg = bios_load_size_512.to_string();
    let output = Command::new("xorriso")
        .args([
            "-as",
            "mkisofs",
            "-R",
            "-J",
            "-V",
            ISO_VOLUME_ID,
            "-iso-level",
            "3",
            "-c",
            "BOOT/BOOT.CAT",
            "-b",
            "BOOT/BIOS/BIOS_ISO.BIN",
            "-no-emul-boot",
            "-boot-load-size",
            &load_size_arg,
            "-eltorito-alt-boot",
            "-e",
            "BOOT/EFI/EFIBOOT.IMG",
            "-no-emul-boot",
            "-isohybrid-gpt-basdat",
            "-part_like_isohybrid",
            "-o",
        ])
        .arg(&config.out_iso_path)
        .arg(root)
        .output()
        .map_err(|e| format!("failed to spawn 'xorriso' (is xorriso installed?): {e}"))?;

    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "xorriso exited with status {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        ));
    }

    // 7. Post-ISO in-place ASTB header patching using resolved ISO-9660 2048B LBAs.
    let kernel_len_u32 = u32::try_from(kernel_elf.len())
        .map_err(|_| "KERNEL.ELF size exceeds u32::MAX".to_string())?;
    let initrd_len_u32 = u32::try_from(initrd_img.len())
        .map_err(|_| "INITRD.IMG size exceeds u32::MAX".to_string())?;
    let locations = patch_iso_astb_in_place(&config.out_iso_path, kernel_len_u32, initrd_len_u32)?;

    // 8. Compute finalized ISO metadata & SHA-256 digest.
    let iso_size_bytes = fs::metadata(&config.out_iso_path)
        .map_err(|e| format!("failed to stat output ISO: {e}"))?
        .len();
    let iso_sha256_hex = sha256_file(&config.out_iso_path)?;

    Ok(IsoBuildSummary {
        out_iso_path: config.out_iso_path.clone(),
        iso_size_bytes,
        iso_sha256_hex,
        bios_iso_size_bytes: bios_iso_bin.len(),
        bios_load_size_512,
        esp_size_bytes: esp_image.bytes.len(),
        esp_bpb: esp_image.bpb,
        initrd_size_bytes: initrd_img.len(),
        initrd_entries,
        update_bundle_size_bytes: sample_update.bytes.len(),
        update_bundle_sha256_hex: sample_update.package_sha256_hex,
        locations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use astralis_updater::manager::{
        patch_bios_boot_header, BiosSlotUpdate, SlotWriteLocation,
        BIOS_BOOT_HEADER_MAGIC as UPD_MAGIC, BIOS_BOOT_HEADER_OFFSET as UPD_OFFSET,
        BIOS_PENDING_SLOT_NONE as UPD_PENDING_NONE,
    };

    /// Verifies every single ASTB offset matches `crates/boot-bios/src/header.rs`
    /// and `astralis_updater::manager::patch_bios_boot_header` byte-for-byte.
    #[test]
    fn astb_header_offsets_match_boot_bios_and_updater_byte_for_byte() {
        // Exact offset invariants from crates/boot-bios/src/header.rs
        assert_eq!(BIOS_BOOT_HEADER_OFFSET, 0x0008);
        assert_eq!(BIOS_BOOT_HEADER_SIZE, 60);
        assert_eq!(OFF_MAGIC, 0x0008);
        assert_eq!(OFF_VERSION, 0x000C);
        assert_eq!(OFF_SECTOR_SIZE, 0x000E);
        assert_eq!(OFF_BOOT_MODE, 0x0010);
        assert_eq!(OFF_ACTIVE_SLOT, 0x0011);
        assert_eq!(OFF_PENDING_SLOT, 0x0012);
        assert_eq!(OFF_BOOT_ATTEMPTS, 0x0013);
        assert_eq!(OFF_SLOT_A_KERNEL_LBA, 0x0014);
        assert_eq!(OFF_SLOT_A_KERNEL_BYTES, 0x001C);
        assert_eq!(OFF_SLOT_A_INITRD_LBA, 0x0020);
        assert_eq!(OFF_SLOT_A_INITRD_BYTES, 0x0028);
        assert_eq!(OFF_SLOT_B_KERNEL_LBA, 0x002C);
        assert_eq!(OFF_SLOT_B_KERNEL_BYTES, 0x0034);
        assert_eq!(OFF_SLOT_B_INITRD_LBA, 0x0038);
        assert_eq!(OFF_SLOT_B_INITRD_BYTES, 0x0040);
        assert_eq!(OFF_SLOT_B_INITRD_BYTES + 4, BIOS_BOOT_HEADER_OFFSET + BIOS_BOOT_HEADER_SIZE);

        // Cross-check constants exported by astralis-updater.
        assert_eq!(BIOS_BOOT_HEADER_OFFSET, UPD_OFFSET);
        assert_eq!(BIOS_BOOT_HEADER_MAGIC, UPD_MAGIC);
        assert_eq!(PENDING_SLOT_NONE, UPD_PENDING_NONE);

        // Build template buffer and patch with mkiso's patcher.
        let mut buf_mkiso = vec![0u8; 512];
        buf_mkiso[0..8].copy_from_slice(&[0xFA, 0xFC, 0xEA, 0x44, 0x7C, 0x00, 0x00, 0x90]);
        buf_mkiso[OFF_MAGIC..OFF_MAGIC + 4].copy_from_slice(&BIOS_BOOT_HEADER_MAGIC);
        buf_mkiso[OFF_VERSION..OFF_VERSION + 2]
            .copy_from_slice(&BIOS_BOOT_HEADER_VERSION.to_le_bytes());
        buf_mkiso[OFF_SECTOR_SIZE..OFF_SECTOR_SIZE + 2]
            .copy_from_slice(&SECTOR_SIZE_ISO.to_le_bytes());
        buf_mkiso[OFF_BOOT_MODE] = BootMode::LiveInstaller as u8;

        let mut buf_updater = buf_mkiso.clone();

        let params = AstbPatchParams::for_live_iso(0x0000_0123, 0x0004_5678, 0x0000_09AB, 0x0012_3456);
        let decoded = patch_astb_header_slice(&mut buf_mkiso, &params).unwrap();

        patch_bios_boot_header(
            &mut buf_updater,
            &BiosSlotUpdate {
                active_slot: SLOT_A,
                pending_slot: None,
                boot_attempts: 0,
                updated_slot: Some(SLOT_A),
                kernel_location: Some(SlotWriteLocation {
                    start_lba: 0x0000_0123,
                    byte_len: 0x0004_5678,
                }),
                initrd_location: Some(SlotWriteLocation {
                    start_lba: 0x0000_09AB,
                    byte_len: 0x0012_3456,
                }),
                clear_initrd: false,
            },
        )
        .unwrap();

        assert_eq!(buf_mkiso, buf_updater, "mkiso and updater ASTB patch bytes must be identical");
        assert_eq!(decoded.magic, *b"ASTB");
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.sector_size, 2048);
        assert_eq!(decoded.boot_mode, 1);
        assert_eq!(decoded.active_slot, 0);
        assert_eq!(decoded.pending_slot, 0xFF);
        assert_eq!(decoded.boot_attempts, 0);
        assert_eq!(decoded.slot_a_kernel_lba, 0x0000_0123);
        assert_eq!(decoded.slot_a_kernel_bytes, 0x0004_5678);
        assert_eq!(decoded.slot_a_initrd_lba, 0x0000_09AB);
        assert_eq!(decoded.slot_a_initrd_bytes, 0x0012_3456);
    }

    #[test]
    fn prepare_bios_iso_image_pads_to_32k_and_validates_magic() {
        let mut fake_stage = vec![0x90u8; 17_824];
        fake_stage[OFF_MAGIC..OFF_MAGIC + 4].copy_from_slice(&BIOS_BOOT_HEADER_MAGIC);
        fake_stage[OFF_VERSION..OFF_VERSION + 2].copy_from_slice(&1u16.to_le_bytes());

        let padded = prepare_bios_iso_image(&fake_stage).unwrap();
        assert_eq!(padded.len(), 32_768);
        assert_eq!(padded.len() / 512, 64);
        assert_eq!(&padded[..fake_stage.len()], &fake_stage[..]);
        assert!(padded[fake_stage.len()..].iter().all(|&b| b == 0));

        // Reject missing ASTB magic
        let mut bad = fake_stage.clone();
        bad[OFF_MAGIC] = b'Z';
        assert!(prepare_bios_iso_image(&bad).is_err());

        // Reject oversized stage (> 32 KiB)
        let mut too_big = vec![0u8; 32_769];
        too_big[OFF_MAGIC..OFF_MAGIC + 4].copy_from_slice(&BIOS_BOOT_HEADER_MAGIC);
        too_big[OFF_VERSION..OFF_VERSION + 2].copy_from_slice(&1u16.to_le_bytes());
        assert!(prepare_bios_iso_image(&too_big).is_err());
    }
}
