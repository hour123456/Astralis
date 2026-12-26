//! Real Bare-Metal Dual-Boot (UEFI + Legacy BIOS) Disk Installation Engine for Astralis OS.
//!
//! Performs full end-to-end installation onto any 512-byte sector [`BlockDevice`]:
//! 1. **GPT + Protective MBR Dual-Boot Partitioning** (`BIOS Boot` LBA 34..=2047, `ESP` FAT32,
//!    `AstralisFS` Root) preserving `mbr.bin` bootstrap code and `AMBR` header at `0x01A8`.
//! 2. **UEFI ESP FAT32 Formatting** (`ASTRALISESP`, strictly FATGEN103 / OVMF / VMware compliant).
//! 3. **ESP Bootloader & Contiguous Kernel/Initrd Copy** (`BOOTX64.EFI`, contiguous `SLOT_A/KERNEL.ELF`
//!    and `SLOT_A/INITRD.IMG`, plus `BOOT.CFG` configured for `BootMode::InstalledDisk`).
//! 4. **Legacy BIOS `ASTB` Header Patching & Stage 2 Installation** (exact byte offsets matching
//!    `crates/boot-bios/src/header.rs`, written to LBA 34, plus LBA 0 `AMBR` verification).
//! 5. **AstralisFS Root Formatting & System Tree Provisioning** (`/system`, `/apps`, `/etc/*`,
//!    `/users/<username>/{Desktop,Documents}` with bilingual guides, `/var/log`, `/updates/*.aupd`).
//! 6. **Post-Install Integrity Self-Verification** (Primary+Backup GPT CRC32, LBA 0 `0x55AA` + `AMBR`,
//!    LBA 34 `ASTB`, and raw sector byte-match at `slot_a_kernel_lba` & `slot_a_initrd_lba`).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use astralis_abi::{AeroThemeColor, BlockDevice, BootMode, BootSlotConfig, HalError, Language, SLOT_A};
use astralis_fs::astralisfs::AstralisFs;
use astralis_fs::fat32::{format_fat32, Fat32Fs};
use astralis_fs::vfs::{FileSystem, FsError};
use drivers_storage::partition::{
    format_disk_gpt_dual_boot, patch_mbr_ambr_header, try_parse_partitions, verify_gpt_consistency,
    BorrowedBlockDevice, DualBootLayout, PartitionBlockDevice, PartitionKind, PartitionScheme,
    MBR_AMBR_MAGIC, MBR_AMBR_OFFSET, MBR_BOOT_CODE_MAX_LEN, MBR_SIGNATURE,
};

// ============================================================================
// Binary Layout Constants (matching `crates/boot-bios/src/header.rs` & `ASTRINIT`)
// ============================================================================

/// Standard HDD/SSD logical sector size in bytes.
pub const SECTOR_SIZE: usize = 512;

/// Magic bytes identifying `BiosBootHeader` at offset `0x0008` in `bios_stage.bin`.
pub const BIOS_BOOT_HEADER_MAGIC: [u8; 4] = *b"ASTB";
/// Expected `BiosBootHeader::version` value.
pub const BIOS_BOOT_HEADER_VERSION: u16 = 1;
/// File offset of `BiosBootHeader` inside `bios_stage.bin`.
pub const BIOS_BOOT_HEADER_OFFSET: usize = 0x0008;
/// Exact byte size of `BiosBootHeader` (`0x0008..0x0044`).
pub const BIOS_BOOT_HEADER_SIZE: usize = 60;
/// Minimum valid byte length of `bios_stage.bin`.
pub const BIOS_STAGE_MIN_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + BIOS_BOOT_HEADER_SIZE;
/// Sentinel encoding `pending_slot = None` in `BiosBootHeader`.
pub const PENDING_SLOT_NONE: u8 = 0xFF;

// Exact byte offsets inside `bios_stage.bin` matching `crates/boot-bios/src/header.rs`.
pub const ASTB_OFF_MAGIC: usize = BIOS_BOOT_HEADER_OFFSET;
pub const ASTB_OFF_VERSION: usize = BIOS_BOOT_HEADER_OFFSET + 0x04;
pub const ASTB_OFF_SECTOR_SIZE: usize = BIOS_BOOT_HEADER_OFFSET + 0x06;
pub const ASTB_OFF_BOOT_MODE: usize = BIOS_BOOT_HEADER_OFFSET + 0x08;
pub const ASTB_OFF_ACTIVE_SLOT: usize = BIOS_BOOT_HEADER_OFFSET + 0x09;
pub const ASTB_OFF_PENDING_SLOT: usize = BIOS_BOOT_HEADER_OFFSET + 0x0A;
pub const ASTB_OFF_BOOT_ATTEMPTS: usize = BIOS_BOOT_HEADER_OFFSET + 0x0B;
pub const ASTB_OFF_SLOT_A_KERNEL_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x0C;
pub const ASTB_OFF_SLOT_A_KERNEL_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x14;
pub const ASTB_OFF_SLOT_A_INITRD_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x18;
pub const ASTB_OFF_SLOT_A_INITRD_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x20;
pub const ASTB_OFF_SLOT_B_KERNEL_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x24;
pub const ASTB_OFF_SLOT_B_KERNEL_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x2C;
pub const ASTB_OFF_SLOT_B_INITRD_LBA: usize = BIOS_BOOT_HEADER_OFFSET + 0x30;
pub const ASTB_OFF_SLOT_B_INITRD_BYTES: usize = BIOS_BOOT_HEADER_OFFSET + 0x38;

/// Offset of `stage2_lba` (`u64` LE) inside LBA 0 `AMBR` header.
pub const AMBR_OFF_STAGE2_LBA: usize = MBR_AMBR_OFFSET + 4;
/// Offset of `stage2_sectors` (`u16` LE) inside LBA 0 `AMBR` header.
pub const AMBR_OFF_STAGE2_SECTORS: usize = MBR_AMBR_OFFSET + 12;

/// Default Astralis OS version string written to `/etc/os-release` and `BOOT.CFG`.
pub const ASTRALIS_OS_VERSION: &str = "1.0.0";
/// Default update manifest URL written to `/etc/update.cfg`.
pub const DEFAULT_UPDATE_URL: &str = "http://10.0.2.2:8080/manifest.json";
/// Default Aero Glass blur radius persisted to `/etc/theme.cfg`.
pub const DEFAULT_THEME_BLUR: u8 = 6;
/// Default Aero Glass opacity persisted to `/etc/theme.cfg`.
pub const DEFAULT_THEME_OPACITY: u8 = 185;

// `ASTRINIT` v1 binary archive constants (matching `tools/mkiso/src/initrd.rs`).
const ASTRINIT_MAGIC: [u8; 8] = *b"ASTRINIT";
const ASTRINIT_VERSION: u32 = 1;
const ASTRINIT_HEADER_SIZE: usize = 16;
const ASTRINIT_ENTRY_SIZE: usize = 80;

// ============================================================================
// Public Installation Data Types
// ============================================================================

/// Complete set of binary images required to install Astralis OS for UEFI + Legacy BIOS dual boot.
#[derive(Debug, Clone, Copy)]
pub struct InstallPayload<'a> {
    /// UEFI x86_64 bootloader (`BOOTX64.EFI`).
    pub uefi_bootloader: &'a [u8],
    /// Legacy BIOS protective-MBR Stage 1 bootstrap (`mbr.bin`, 512 bytes with `AMBR` at `0x1A8`).
    pub bios_mbr: &'a [u8],
    /// Legacy BIOS Stage 2 bootloader (`bios_stage.bin` with `ASTB` header at `0x08`).
    pub bios_stage: &'a [u8],
    /// Astralis OS 64-bit higher-half kernel (`KERNEL.ELF`).
    pub kernel_elf: &'a [u8],
    /// `ASTRINIT` initial ramdisk (`INITRD.IMG`).
    pub initrd_img: &'a [u8],
    /// Optional offline signed update bundle (`astralis-1.0.1.aupd`) copied to `/updates/`.
    pub sample_update_aupd: Option<&'a [u8]>,
}

impl<'a> InstallPayload<'a> {
    /// Extracts `BOOTX64.EFI`, `mbr.bin`, `bios_stage.bin`, and optional `update_v1.0.1.aupd`
    /// directly from an `ASTRINIT` v1 `INITRD.IMG` slice and combines them with `kernel_elf`.
    pub fn from_initrd_and_kernel(
        kernel_elf: &'a [u8],
        initrd_img: &'a [u8],
    ) -> Result<Self, InstallError> {
        let uefi_bootloader = extract_initrd_file(initrd_img, "payload/BOOTX64.EFI")
            .ok_or(InstallError::InvalidPayload("missing payload/BOOTX64.EFI in INITRD.IMG"))?;
        let bios_mbr = extract_initrd_file(initrd_img, "payload/mbr.bin")
            .ok_or(InstallError::InvalidPayload("missing payload/mbr.bin in INITRD.IMG"))?;
        let bios_stage = extract_initrd_file(initrd_img, "payload/bios_stage.bin")
            .ok_or(InstallError::InvalidPayload("missing payload/bios_stage.bin in INITRD.IMG"))?;
        let sample_update_aupd = extract_initrd_file(initrd_img, "payload/update_v1.0.1.aupd");

        Ok(Self {
            uefi_bootloader,
            bios_mbr,
            bios_stage,
            kernel_elf,
            initrd_img,
            sample_update_aupd,
        })
    }
}

/// User-selected installation and OOBE configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallConfig {
    pub language: Language,
    pub timezone: String,
    pub username: String,
    pub hostname: String,
    pub theme: AeroThemeColor,
    pub auto_update: bool,
}

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            language: Language::Korean,
            timezone: String::from("Asia/Seoul (KST)"),
            username: String::from("user"),
            hostname: String::from("ASTRALIS-PC"),
            theme: AeroThemeColor::Sky,
            auto_update: true,
        }
    }
}

impl InstallConfig {
    /// Returns a filesystem-safe username (preserving valid UTF-8/Korean characters, stripping `/` and `\0`).
    pub fn sanitized_username(&self) -> String {
        let cleaned: String = self
            .username
            .trim()
            .chars()
            .filter(|&c| c != '/' && c != '\\' && c != '\0' && !c.is_control())
            .take(48)
            .collect();
        if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
            String::from("user")
        } else {
            cleaned
        }
    }

    /// Returns a clean hostname (ASCII alphanumeric, `-`, `_`), defaulting to `"ASTRALIS-PC"`.
    pub fn sanitized_hostname(&self) -> String {
        let cleaned: String = self
            .hostname
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(48)
            .collect();
        if cleaned.is_empty() {
            String::from("ASTRALIS-PC")
        } else {
            cleaned
        }
    }
}

/// Discrete phase of the 6-step Astralis OS installation pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStage {
    Partitioning = 0,
    FormattingEsp = 1,
    CopyingBootAndKernel = 2,
    ConfiguringDualBoot = 3,
    InstallingSystemFiles = 4,
    VerifyingInstallation = 5,
    Completed = 6,
}

impl InstallStage {
    /// The 6 ordered active checklist steps displayed in the Aero Setup progress screen.
    pub const ALL_STEPS: [Self; 6] = [
        Self::Partitioning,
        Self::FormattingEsp,
        Self::CopyingBootAndKernel,
        Self::ConfiguringDualBoot,
        Self::InstallingSystemFiles,
        Self::VerifyingInstallation,
    ];

    /// Zero-based stage ordinal (`0..=6`; `6` means all 6 checklist items are complete).
    #[inline]
    pub const fn step_index(self) -> usize {
        self as usize
    }

    /// Localized stage title for the Windows 7 Aero Setup checklist.
    pub const fn title(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Partitioning, Language::Korean) => "파티션 구성",
            (Self::Partitioning, Language::English) => "Partitioning disk (GPT Dual-Boot)",
            (Self::FormattingEsp, Language::Korean) => "ESP 포맷",
            (Self::FormattingEsp, Language::English) => "Formatting EFI System Partition (FAT32)",
            (Self::CopyingBootAndKernel, Language::Korean) => "부트로더 및 커널 복사",
            (Self::CopyingBootAndKernel, Language::English) => "Copying bootloader and kernel",
            (Self::ConfiguringDualBoot, Language::Korean) => "BIOS/UEFI 듀얼 부트 설정",
            (Self::ConfiguringDualBoot, Language::English) => "Configuring BIOS/UEFI dual boot",
            (Self::InstallingSystemFiles, Language::Korean) => "AstralisFS 시스템 파일 설치",
            (Self::InstallingSystemFiles, Language::English) => "Installing AstralisFS system files",
            (Self::VerifyingInstallation, Language::Korean) => "설치 무결성 검증",
            (Self::VerifyingInstallation, Language::English) => "Verifying installation integrity",
            (Self::Completed, Language::Korean) => "설치 완료",
            (Self::Completed, Language::English) => "Installation complete",
        }
    }
}

/// Live progress snapshot emitted by [`install_to_disk`] to drive UI progress bars and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallProgress {
    pub percent: u8,
    pub stage: InstallStage,
    pub detail_kr: String,
    pub detail_en: String,
}

impl InstallProgress {
    /// Creates a new progress update with Korean and English status details.
    pub fn new(
        percent: u8,
        stage: InstallStage,
        detail_kr: impl Into<String>,
        detail_en: impl Into<String>,
    ) -> Self {
        Self {
            percent: percent.min(100),
            stage,
            detail_kr: detail_kr.into(),
            detail_en: detail_en.into(),
        }
    }

    /// Returns the localized detail message for `lang`.
    pub fn detail(&self, lang: Language) -> &str {
        match lang {
            Language::Korean => &self.detail_kr,
            Language::English => &self.detail_en,
        }
    }
}

/// Verified installation summary returned on successful completion of [`install_to_disk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub layout: DualBootLayout,
    pub bios_boot_lba: u64,
    pub bios_stage_sectors: u16,
    pub esp_start_lba: u64,
    pub esp_sectors: u64,
    pub root_start_lba: u64,
    pub root_sectors: u64,
    pub kernel_esp_rel_lba: u64,
    pub kernel_disk_lba: u64,
    pub kernel_bytes: u32,
    pub initrd_esp_rel_lba: u64,
    pub initrd_disk_lba: u64,
    pub initrd_bytes: u32,
    pub sample_update_installed: bool,
    pub gpt_verified: bool,
    pub bios_header_verified: bool,
    pub kernel_lba_verified: bool,
}

/// Parameters patched into `bios_stage.bin`'s `ASTB` header for HDD/SSD boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BiosStageDiskParams {
    pub boot_mode: BootMode,
    pub active_slot: u8,
    pub pending_slot: u8,
    pub boot_attempts: u8,
    pub slot_a_kernel_lba: u64,
    pub slot_a_kernel_bytes: u32,
    pub slot_a_initrd_lba: u64,
    pub slot_a_initrd_bytes: u32,
}

/// Errors encountered during validation, partitioning, formatting, file copy, or self-verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    ReadOnlyDisk,
    UnsupportedSectorSize(usize),
    InvalidPayload(&'static str),
    InvalidBiosMbr,
    InvalidBiosStageHeader,
    BiosStageTooLarge {
        sectors_needed: u64,
        max_sectors: u64,
    },
    PartitionError(HalError),
    EspFormatError(FsError),
    EspWriteError(FsError),
    RootFormatError(FsError),
    RootWriteError(FsError),
    DiskIo(HalError),
    VerificationFailed(&'static str),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnlyDisk => write!(f, "target disk is read-only"),
            Self::UnsupportedSectorSize(sz) => {
                write!(f, "unsupported disk sector size ({sz} bytes; expected 512)")
            }
            Self::InvalidPayload(reason) => write!(f, "invalid installation payload: {reason}"),
            Self::InvalidBiosMbr => {
                write!(f, "invalid mbr.bin payload (missing AMBR header at 0x1A8)")
            }
            Self::InvalidBiosStageHeader => {
                write!(f, "invalid bios_stage.bin payload (missing ASTB v1 header at 0x08)")
            }
            Self::BiosStageTooLarge {
                sectors_needed,
                max_sectors,
            } => write!(
                f,
                "bios_stage.bin requires {sectors_needed} sectors, exceeding BIOS Boot partition ({max_sectors} sectors)"
            ),
            Self::PartitionError(e) => write!(f, "GPT partitioning failed: {e}"),
            Self::EspFormatError(e) => write!(f, "FAT32 ESP format/mount failed: {e}"),
            Self::EspWriteError(e) => write!(f, "ESP file write failed: {e}"),
            Self::RootFormatError(e) => write!(f, "AstralisFS root format/mount failed: {e}"),
            Self::RootWriteError(e) => write!(f, "AstralisFS system file write failed: {e}"),
            Self::DiskIo(e) => write!(f, "raw disk I/O error: {e}"),
            Self::VerificationFailed(reason) => {
                write!(f, "post-install verification failed: {reason}")
            }
        }
    }
}

impl InstallError {
    /// Returns a user-friendly localized error message for the Setup UI.
    pub fn localized_message(&self, lang: Language) -> String {
        match lang {
            Language::Korean => match self {
                Self::ReadOnlyDisk => {
                    String::from("선택한 디스크가 읽기 전용입니다. 쓰기 가능한 디스크를 선택하세요.")
                }
                Self::UnsupportedSectorSize(sz) => {
                    format!("지원하지 않는 섹터 크기({sz}B)입니다. 512바이트 섹터 디스크가 필요합니다.")
                }
                Self::InvalidPayload(r) => format!("설치 페이로드가 올바르지 않습니다: {r}"),
                Self::InvalidBiosMbr => {
                    String::from("Legacy BIOS MBR 이미지(mbr.bin)에서 AMBR 헤더를 찾을 수 없습니다.")
                }
                Self::InvalidBiosStageHeader => {
                    String::from("Legacy BIOS Stage 2 이미지에서 ASTB 헤더를 찾을 수 없습니다.")
                }
                Self::BiosStageTooLarge {
                    sectors_needed,
                    max_sectors,
                } => format!(
                    "BIOS 부트로더 크기({sectors_needed} 섹터)가 BIOS Boot 파티션({max_sectors} 섹터)을 초과합니다."
                ),
                Self::PartitionError(e) => format!("GPT 파티션 구성 중 오류가 발생했습니다: {e}"),
                Self::EspFormatError(e) => format!("EFI 시스템 파티션(FAT32) 포맷 실패: {e}"),
                Self::EspWriteError(e) => format!("부트로더/커널 파일 복사 실패: {e}"),
                Self::RootFormatError(e) => format!("AstralisFS 루트 파티션 포맷 실패: {e}"),
                Self::RootWriteError(e) => format!("AstralisFS 시스템 파일 기록 실패: {e}"),
                Self::DiskIo(e) => format!("디스크 입출력(I/O) 오류: {e}"),
                Self::VerificationFailed(r) => format!("설치 무결성 검증 실패: {r}"),
            },
            Language::English => format!("{self}"),
        }
    }
}

// ============================================================================
// Helper Functions (Theme Config Key, ASTRINIT Extractor, ASTB Patcher)
// ============================================================================

/// Canonical lowercase config key persisted in `/etc/theme.cfg`.
pub const fn theme_config_key(theme: AeroThemeColor) -> &'static str {
    match theme {
        AeroThemeColor::Sky => "sky",
        AeroThemeColor::Frost => "frost",
        AeroThemeColor::Aurora => "aurora",
        AeroThemeColor::Graphite => "graphite",
        AeroThemeColor::Emerald => "emerald",
        AeroThemeColor::Ruby => "ruby",
    }
}

/// Parses a `/etc/theme.cfg` theme key back into [`AeroThemeColor`].
pub fn parse_theme_config_key(key: &str) -> Option<AeroThemeColor> {
    match key.trim().to_ascii_lowercase().as_str() {
        "sky" | "blue" => Some(AeroThemeColor::Sky),
        "frost" | "ice" => Some(AeroThemeColor::Frost),
        "aurora" | "cyan" | "teal" => Some(AeroThemeColor::Aurora),
        "graphite" | "dark" | "slate" => Some(AeroThemeColor::Graphite),
        "emerald" | "green" => Some(AeroThemeColor::Emerald),
        "ruby" | "red" => Some(AeroThemeColor::Ruby),
        _ => None,
    }
}

/// Zero-copy lookup of a relative path inside an `ASTRINIT` v1 `INITRD.IMG` archive.
pub fn extract_initrd_file<'a>(archive: &'a [u8], target_path: &str) -> Option<&'a [u8]> {
    if archive.len() < ASTRINIT_HEADER_SIZE {
        return None;
    }
    if archive[0..8] != ASTRINIT_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(archive[8..12].try_into().ok()?);
    if version != ASTRINIT_VERSION {
        return None;
    }
    let file_count = u32::from_le_bytes(archive[12..16].try_into().ok()?) as usize;
    let table_bytes = file_count.checked_mul(ASTRINIT_ENTRY_SIZE)?;
    let data_start = ASTRINIT_HEADER_SIZE.checked_add(table_bytes)?;
    if data_start > archive.len() {
        return None;
    }

    let wanted = target_path.trim_start_matches('/');
    for idx in 0..file_count {
        let base = ASTRINIT_HEADER_SIZE + idx * ASTRINIT_ENTRY_SIZE;
        let name_raw = &archive[base..base + 64];
        let name_len = name_raw.iter().position(|&b| b == 0).unwrap_or(64);
        let Ok(name) = core::str::from_utf8(&name_raw[..name_len]) else {
            continue;
        };
        if name == wanted {
            let offset = u64::from_le_bytes(archive[base + 64..base + 72].try_into().ok()?) as usize;
            let size = u64::from_le_bytes(archive[base + 72..base + 80].try_into().ok()?) as usize;
            let end = offset.checked_add(size)?;
            if offset < data_start || end > archive.len() {
                return None;
            }
            return Some(&archive[offset..end]);
        }
    }
    None
}

/// Validates and patches `bios_stage.bin`'s `ASTB` header (`0x0008..0x0044`) for 512-byte
/// installed HDD/SSD boot, returning a 512-byte-aligned buffer ready to write at LBA 34.
pub fn patch_bios_stage_for_disk(
    raw_stage: &[u8],
    params: &BiosStageDiskParams,
) -> Result<Vec<u8>, InstallError> {
    if raw_stage.len() < BIOS_STAGE_MIN_BYTES {
        return Err(InstallError::InvalidBiosStageHeader);
    }
    if raw_stage[ASTB_OFF_MAGIC..ASTB_OFF_MAGIC + 4] != BIOS_BOOT_HEADER_MAGIC {
        return Err(InstallError::InvalidBiosStageHeader);
    }
    let version = u16::from_le_bytes([
        raw_stage[ASTB_OFF_VERSION],
        raw_stage[ASTB_OFF_VERSION + 1],
    ]);
    if version != BIOS_BOOT_HEADER_VERSION {
        return Err(InstallError::InvalidBiosStageHeader);
    }

    let sectors = div_ceil_usize(raw_stage.len(), SECTOR_SIZE).max(1);
    let mut padded = vec![0u8; sectors * SECTOR_SIZE];
    padded[..raw_stage.len()].copy_from_slice(raw_stage);

    // Patch exact fields matching `crates/boot-bios/src/header.rs` `BiosBootHeader`.
    padded[ASTB_OFF_SECTOR_SIZE..ASTB_OFF_SECTOR_SIZE + 2]
        .copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    padded[ASTB_OFF_BOOT_MODE] = params.boot_mode as u8;
    padded[ASTB_OFF_ACTIVE_SLOT] = params.active_slot;
    padded[ASTB_OFF_PENDING_SLOT] = params.pending_slot;
    padded[ASTB_OFF_BOOT_ATTEMPTS] = params.boot_attempts;
    padded[ASTB_OFF_SLOT_A_KERNEL_LBA..ASTB_OFF_SLOT_A_KERNEL_LBA + 8]
        .copy_from_slice(&params.slot_a_kernel_lba.to_le_bytes());
    padded[ASTB_OFF_SLOT_A_KERNEL_BYTES..ASTB_OFF_SLOT_A_KERNEL_BYTES + 4]
        .copy_from_slice(&params.slot_a_kernel_bytes.to_le_bytes());
    padded[ASTB_OFF_SLOT_A_INITRD_LBA..ASTB_OFF_SLOT_A_INITRD_LBA + 8]
        .copy_from_slice(&params.slot_a_initrd_lba.to_le_bytes());
    padded[ASTB_OFF_SLOT_A_INITRD_BYTES..ASTB_OFF_SLOT_A_INITRD_BYTES + 4]
        .copy_from_slice(&params.slot_a_initrd_bytes.to_le_bytes());

    // Clear Slot B fields cleanly on fresh installation.
    padded[ASTB_OFF_SLOT_B_KERNEL_LBA..ASTB_OFF_SLOT_B_KERNEL_LBA + 8]
        .copy_from_slice(&0u64.to_le_bytes());
    padded[ASTB_OFF_SLOT_B_KERNEL_BYTES..ASTB_OFF_SLOT_B_KERNEL_BYTES + 4]
        .copy_from_slice(&0u32.to_le_bytes());
    padded[ASTB_OFF_SLOT_B_INITRD_LBA..ASTB_OFF_SLOT_B_INITRD_LBA + 8]
        .copy_from_slice(&0u64.to_le_bytes());
    padded[ASTB_OFF_SLOT_B_INITRD_BYTES..ASTB_OFF_SLOT_B_INITRD_BYTES + 4]
        .copy_from_slice(&0u32.to_le_bytes());

    Ok(padded)
}

#[inline]
const fn div_ceil_usize(a: usize, b: usize) -> usize {
    if a == 0 {
        0
    } else {
        (a - 1) / b + 1
    }
}

fn validate_payload(payload: &InstallPayload<'_>) -> Result<u16, InstallError> {
    if payload.uefi_bootloader.is_empty() {
        return Err(InstallError::InvalidPayload("uefi_bootloader is empty"));
    }
    if payload.kernel_elf.is_empty() {
        return Err(InstallError::InvalidPayload("kernel_elf is empty"));
    }
    if payload.kernel_elf.len() > u32::MAX as usize {
        return Err(InstallError::InvalidPayload("kernel_elf exceeds 4 GiB"));
    }
    if payload.initrd_img.len() > u32::MAX as usize {
        return Err(InstallError::InvalidPayload("initrd_img exceeds 4 GiB"));
    }
    if payload.bios_mbr.len() < MBR_BOOT_CODE_MAX_LEN {
        return Err(InstallError::InvalidBiosMbr);
    }
    if payload.bios_mbr[MBR_AMBR_OFFSET..MBR_AMBR_OFFSET + 4] != MBR_AMBR_MAGIC {
        return Err(InstallError::InvalidBiosMbr);
    }
    if payload.bios_stage.len() < BIOS_STAGE_MIN_BYTES {
        return Err(InstallError::InvalidBiosStageHeader);
    }
    if payload.bios_stage[ASTB_OFF_MAGIC..ASTB_OFF_MAGIC + 4] != BIOS_BOOT_HEADER_MAGIC {
        return Err(InstallError::InvalidBiosStageHeader);
    }
    let stage_ver = u16::from_le_bytes([
        payload.bios_stage[ASTB_OFF_VERSION],
        payload.bios_stage[ASTB_OFF_VERSION + 1],
    ]);
    if stage_ver != BIOS_BOOT_HEADER_VERSION {
        return Err(InstallError::InvalidBiosStageHeader);
    }

    let stage2_sectors_usize = div_ceil_usize(payload.bios_stage.len(), SECTOR_SIZE).max(1);
    u16::try_from(stage2_sectors_usize).map_err(|_| InstallError::BiosStageTooLarge {
        sectors_needed: stage2_sectors_usize as u64,
        max_sectors: u16::MAX as u64,
    })
}

fn emit_progress<F: FnMut(InstallProgress)>(
    on_progress: &mut F,
    percent: u8,
    stage: InstallStage,
    detail_kr: &str,
    detail_en: &str,
) {
    on_progress(InstallProgress::new(percent, stage, detail_kr, detail_en));
}

fn build_korean_welcome_guide(username: &str, hostname: &str) -> String {
    format!(
        "============================================================\n\
         Astralis OS 1.0 (x86_64)에 오신 것을 환영합니다!\n\
         ============================================================\n\
         \n\
         안녕하세요, {username}님! ({hostname})\n\
         Astralis OS 1.0이 디스크에 성공적으로 설치되었습니다.\n\
         \n\
         [주요 기능 안내]\n\
         1. Windows Vista/7 Aero 글래스 데스크톱:\n\
            - 제어판 -> 개인 설정에서 6가지 Aero 글래스 테마 색상과 블러 강도를 변경할 수 있습니다.\n\
            - 창 제목 표시줄을 화면 좌/우/상단 모서리로 드래그하면 Aero Snap이 동작합니다.\n\
         \n\
         2. 한국어 2벌식 IME 및 다국어 전환:\n\
            - 작업 표시줄 우측 하단의 [한/EN] 버튼 또는 한/영 키로 즉시 한글 입력을 전환할 수 있습니다.\n\
         \n\
         3. AstralisFS 저널링 파일시스템 & 듀얼 부트:\n\
            - UEFI(GPT + FAT32 ESP)와 Legacy BIOS(MBR + BIOS Boot) 양쪽에서 모두 부팅됩니다.\n\
            - 전원 차단 시에도 메타데이터 저널(WAL)이 자동으로 복구됩니다.\n\
         \n\
         4. A/B 슬롯 안전 자동 업데이트:\n\
            - Ed25519 디지털 서명이 검증된 .aupd 패키지로 비활성 슬롯에 안전하게 업데이트합니다.\n\
            - /updates/astralis-1.0.1.aupd 패키지로 오프라인 업데이트를 바로 체험해 보세요!\n"
    )
}

fn build_english_welcome_guide(username: &str, hostname: &str) -> String {
    format!(
        "============================================================\n\
         Welcome to Astralis OS 1.0 (x86_64)!\n\
         ============================================================\n\
         \n\
         Hello {username}! ({hostname})\n\
         Astralis OS 1.0 has been cleanly installed to your disk.\n\
         \n\
         [Highlights]\n\
         1. Windows Vista/7 Aero Glass Desktop:\n\
            - Open Control Panel -> Personalization to switch among 6 Aero Glass themes.\n\
            - Drag any window to the left, right, or top edge for instant Aero Snap.\n\
         \n\
         2. Built-in Korean 2-Beolsik IME & Bilingual UI:\n\
            - Switch between Korean and English live from the taskbar or Control Panel.\n\
         \n\
         3. Dual-Boot UEFI + Legacy BIOS & Journaled AstralisFS:\n\
            - Supports both 64-bit UEFI (FAT32 ESP) and Legacy BIOS HDD boot.\n\
            - Write-Ahead Logged (WAL) metadata protects your files against sudden power loss.\n\
         \n\
         4. Ed25519-Signed A/B Atomic Updates:\n\
            - Updates stage safely to the inactive slot with automatic bootloader rollback.\n\
            - Try the bundled offline update package at /updates/astralis-1.0.1.aupd!\n"
    )
}

// ============================================================================
// Core Dual-Boot Bare-Metal Disk Installer (`install_to_disk`)
// ============================================================================

/// Installs Astralis OS onto `disk` with full UEFI + Legacy BIOS dual-boot support,
/// FAT32 ESP, journaled AstralisFS root filesystem, system configs, and post-install self-verification.
pub fn install_to_disk<D, F>(
    disk: &mut D,
    payload: &InstallPayload<'_>,
    cfg: &InstallConfig,
    on_progress: &mut F,
) -> Result<InstallReport, InstallError>
where
    D: BlockDevice + ?Sized,
    F: FnMut(InstallProgress),
{
    if disk.is_read_only() {
        return Err(InstallError::ReadOnlyDisk);
    }
    let sec_sz = disk.sector_size();
    if sec_sz != SECTOR_SIZE {
        return Err(InstallError::UnsupportedSectorSize(sec_sz));
    }

    let stage2_sectors = validate_payload(payload)?;
    let username = cfg.sanitized_username();
    let hostname = cfg.sanitized_hostname();

    // ------------------------------------------------------------------------
    // Step 1 (0 -> 15%): Partition disk with GPT + Protective MBR Dual-Boot Layout
    // ------------------------------------------------------------------------
    emit_progress(
        on_progress,
        2,
        InstallStage::Partitioning,
        "디스크에 GPT 및 UEFI/BIOS 듀얼 부트 파티션을 구성하는 중...",
        "Creating GPT and UEFI/BIOS dual-boot partition table...",
    );

    // Prepare 440-byte MBR bootstrap code with AMBR stage2_lba=34 and exact stage2_sectors.
    let mut mbr_stage1 = [0u8; SECTOR_SIZE];
    let copy_len = payload.bios_mbr.len().min(MBR_BOOT_CODE_MAX_LEN);
    mbr_stage1[..copy_len].copy_from_slice(&payload.bios_mbr[..copy_len]);
    if !patch_mbr_ambr_header(&mut mbr_stage1, 34, stage2_sectors) {
        return Err(InstallError::InvalidBiosMbr);
    }

    let layout = format_disk_gpt_dual_boot(disk, Some(&mbr_stage1[..MBR_BOOT_CODE_MAX_LEN]))
        .map_err(InstallError::PartitionError)?;

    let bios_boot_lba = layout.bios_boot.start_lba;
    if (stage2_sectors as u64) > layout.bios_boot.sector_count {
        return Err(InstallError::BiosStageTooLarge {
            sectors_needed: stage2_sectors as u64,
            max_sectors: layout.bios_boot.sector_count,
        });
    }

    // Ensure LBA 0 AMBR exactly matches the allocated `bios_boot_lba` and `stage2_sectors`.
    ensure_lba0_ambr(disk, bios_boot_lba, stage2_sectors)?;

    emit_progress(
        on_progress,
        15,
        InstallStage::Partitioning,
        "GPT 파티션(BIOS Boot, EFI ESP, AstralisFS) 구성 완료",
        "GPT partitions (BIOS Boot, EFI ESP, AstralisFS) created",
    );

    // ------------------------------------------------------------------------
    // Step 2 (15 -> 35%): Format & Mount FAT32 EFI System Partition ("ASTRALISESP")
    // ------------------------------------------------------------------------
    emit_progress(
        on_progress,
        18,
        InstallStage::FormattingEsp,
        "EFI 시스템 파티션(ESP)을 FAT32로 포맷하는 중...",
        "Formatting EFI System Partition (ESP) as FAT32...",
    );

    let (esp_rel_kernel_lba, esp_rel_initrd_lba) = {
        let mut esp_dev = PartitionBlockDevice::from_entry(BorrowedBlockDevice(disk), &layout.esp)
            .map_err(InstallError::PartitionError)?;

        let _bpb =
            format_fat32(&mut esp_dev, "ASTRALISESP").map_err(InstallError::EspFormatError)?;

        emit_progress(
            on_progress,
            30,
            InstallStage::FormattingEsp,
            "FAT32 ESP 파일시스템 마운트 중...",
            "Mounting FAT32 EFI System Partition...",
        );

        let mut esp_fs = Fat32Fs::mount(esp_dev).map_err(InstallError::EspFormatError)?;

        emit_progress(
            on_progress,
            35,
            InstallStage::FormattingEsp,
            "EFI 시스템 파티션 포맷 및 마운트 완료",
            "EFI System Partition formatted and mounted",
        );

        // --------------------------------------------------------------------
        // Step 3 (35 -> 60%): Populate ESP with UEFI Bootloader, Contiguous
        // KERNEL.ELF & INITRD.IMG, and BOOT.CFG
        // --------------------------------------------------------------------
        emit_progress(
            on_progress,
            38,
            InstallStage::CopyingBootAndKernel,
            "ESP 부팅 디렉터리(/EFI/BOOT, /ASTRALIS/SLOT_A, SLOT_B) 생성 중...",
            "Creating ESP boot directories (/EFI/BOOT, /ASTRALIS/SLOT_A, SLOT_B)...",
        );

        for dir in [
            "/EFI",
            "/EFI/BOOT",
            "/ASTRALIS",
            "/ASTRALIS/SLOT_A",
            "/ASTRALIS/SLOT_B",
        ] {
            esp_fs
                .create_dir(dir)
                .map_err(InstallError::EspWriteError)?;
        }

        emit_progress(
            on_progress,
            43,
            InstallStage::CopyingBootAndKernel,
            "UEFI 부트로더(/EFI/BOOT/BOOTX64.EFI) 복사 중...",
            "Copying UEFI bootloader (/EFI/BOOT/BOOTX64.EFI)...",
        );
        esp_fs
            .write_file("/EFI/BOOT/BOOTX64.EFI", payload.uefi_bootloader)
            .map_err(InstallError::EspWriteError)?;

        emit_progress(
            on_progress,
            49,
            InstallStage::CopyingBootAndKernel,
            "64비트 커널(/ASTRALIS/SLOT_A/KERNEL.ELF) 연속 섹터 기록 중...",
            "Writing 64-bit kernel (/ASTRALIS/SLOT_A/KERNEL.ELF) contiguously...",
        );
        let k_rel_lba = esp_fs
            .write_file_contiguous("/ASTRALIS/SLOT_A/KERNEL.ELF", payload.kernel_elf)
            .map_err(InstallError::EspWriteError)?;

        emit_progress(
            on_progress,
            55,
            InstallStage::CopyingBootAndKernel,
            "초기 램디스크(/ASTRALIS/SLOT_A/INITRD.IMG) 연속 섹터 기록 중...",
            "Writing initial ramdisk (/ASTRALIS/SLOT_A/INITRD.IMG) contiguously...",
        );
        let i_rel_lba = esp_fs
            .write_file_contiguous("/ASTRALIS/SLOT_A/INITRD.IMG", payload.initrd_img)
            .map_err(InstallError::EspWriteError)?;

        emit_progress(
            on_progress,
            58,
            InstallStage::CopyingBootAndKernel,
            "A/B 슬롯 부팅 설정(/ASTRALIS/BOOT.CFG) 기록 중...",
            "Writing A/B slot boot configuration (/ASTRALIS/BOOT.CFG)...",
        );
        let boot_cfg = BootSlotConfig {
            active_slot: SLOT_A,
            pending_slot: None,
            boot_attempts: 0,
            slot_a_version: String::from(ASTRALIS_OS_VERSION),
            slot_b_version: String::from(ASTRALIS_OS_VERSION),
            boot_mode: BootMode::InstalledDisk,
            default_lang: cfg.language,
        };
        esp_fs
            .write_file("/ASTRALIS/BOOT.CFG", boot_cfg.serialize().as_bytes())
            .map_err(InstallError::EspWriteError)?;

        esp_fs.sync().map_err(InstallError::EspWriteError)?;
        let _ = esp_fs.into_device();

        (k_rel_lba, i_rel_lba)
    };

    emit_progress(
        on_progress,
        60,
        InstallStage::CopyingBootAndKernel,
        "UEFI 부트로더, 커널 및 램디스크 복사 완료",
        "UEFI bootloader, kernel, and initrd copied",
    );

    // ------------------------------------------------------------------------
    // Step 4 (60 -> 72%): Patch `bios_stage.bin` ASTB Header & Write to LBA 34
    // ------------------------------------------------------------------------
    emit_progress(
        on_progress,
        62,
        InstallStage::ConfiguringDualBoot,
        "Legacy BIOS Stage 2 (ASTB) 헤더에 커널/램디스크 LBA 패치 중...",
        "Patching Legacy BIOS Stage 2 (ASTB) header with kernel/initrd LBAs...",
    );

    let kernel_disk_lba = layout
        .esp
        .start_lba
        .checked_add(esp_rel_kernel_lba)
        .ok_or(InstallError::VerificationFailed("kernel LBA overflow"))?;
    let kernel_bytes = payload.kernel_elf.len() as u32;

    let initrd_bytes = payload.initrd_img.len() as u32;
    let initrd_disk_lba = if initrd_bytes == 0 {
        0
    } else {
        layout
            .esp
            .start_lba
            .checked_add(esp_rel_initrd_lba)
            .ok_or(InstallError::VerificationFailed("initrd LBA overflow"))?
    };

    let bios_params = BiosStageDiskParams {
        boot_mode: BootMode::InstalledDisk,
        active_slot: SLOT_A,
        pending_slot: PENDING_SLOT_NONE,
        boot_attempts: 0,
        slot_a_kernel_lba: kernel_disk_lba,
        slot_a_kernel_bytes: kernel_bytes,
        slot_a_initrd_lba: initrd_disk_lba,
        slot_a_initrd_bytes: initrd_bytes,
    };

    let patched_stage = patch_bios_stage_for_disk(payload.bios_stage, &bios_params)?;

    emit_progress(
        on_progress,
        67,
        InstallStage::ConfiguringDualBoot,
        "패치된 BIOS Stage 2 부트로더를 BIOS Boot 파티션(LBA 34)에 기록 중...",
        "Writing patched BIOS Stage 2 bootloader to BIOS Boot partition (LBA 34)...",
    );

    disk.write_sectors(bios_boot_lba, &patched_stage)
        .map_err(InstallError::DiskIo)?;

    // Double-check LBA 0 AMBR header still holds exact `stage2_lba` and `stage2_sectors`.
    ensure_lba0_ambr(disk, bios_boot_lba, stage2_sectors)?;
    disk.flush().map_err(InstallError::DiskIo)?;

    emit_progress(
        on_progress,
        72,
        InstallStage::ConfiguringDualBoot,
        "UEFI + Legacy BIOS 듀얼 부트로더 구성 완료",
        "UEFI + Legacy BIOS dual bootloader configured",
    );

    // ------------------------------------------------------------------------
    // Step 5 (72 -> 92%): Format & Populate AstralisFS Root Partition
    // ------------------------------------------------------------------------
    emit_progress(
        on_progress,
        74,
        InstallStage::InstallingSystemFiles,
        "루트 파티션을 저널링 AstralisFS로 포맷하는 중...",
        "Formatting root partition as journaled AstralisFS...",
    );

    let sample_update_installed = {
        let root_dev = PartitionBlockDevice::from_entry(BorrowedBlockDevice(disk), &layout.root)
            .map_err(InstallError::PartitionError)?;

        let mut root_fs =
            AstralisFs::format(root_dev, "AstralisOS").map_err(InstallError::RootFormatError)?;

        emit_progress(
            on_progress,
            80,
            InstallStage::InstallingSystemFiles,
            "AstralisFS 시스템 디렉터리 구조 생성 중...",
            "Creating AstralisFS system directory hierarchy...",
        );

        let user_home = format!("/users/{username}");
        let user_desktop = format!("{user_home}/Desktop");
        let user_docs = format!("{user_home}/Documents");

        for dir in [
            "/system",
            "/apps",
            "/etc",
            "/users",
            user_home.as_str(),
            user_desktop.as_str(),
            user_docs.as_str(),
            "/var",
            "/var/log",
            "/updates",
        ] {
            root_fs
                .create_dir(dir)
                .map_err(InstallError::RootWriteError)?;
        }

        emit_progress(
            on_progress,
            84,
            InstallStage::InstallingSystemFiles,
            "시스템 구성 파일(/etc/*) 및 사용자 안내문 기록 중...",
            "Writing system configuration (/etc/*) and welcome guides...",
        );

        write_system_config_files(&mut root_fs, cfg, &username, &hostname)?;

        let mut installed_sample = false;
        if let Some(aupd_bytes) = payload.sample_update_aupd {
            emit_progress(
                on_progress,
                88,
                InstallStage::InstallingSystemFiles,
                "오프라인 서명 업데이트 패키지(/updates/astralis-1.0.1.aupd) 복사 중...",
                "Copying signed offline update package (/updates/astralis-1.0.1.aupd)...",
            );
            root_fs
                .write_file("/updates/astralis-1.0.1.aupd", aupd_bytes)
                .map_err(InstallError::RootWriteError)?;
            installed_sample = true;
        }

        root_fs.sync().map_err(InstallError::RootWriteError)?;
        let _ = root_fs.into_device();
        installed_sample
    };

    disk.flush().map_err(InstallError::DiskIo)?;

    emit_progress(
        on_progress,
        92,
        InstallStage::InstallingSystemFiles,
        "AstralisFS 시스템 파일 및 사용자 환경 설치 완료",
        "AstralisFS system files and user environment installed",
    );

    // ------------------------------------------------------------------------
    // Step 6 (92 -> 100%): Self-Verify Installed Disk
    // ------------------------------------------------------------------------
    emit_progress(
        on_progress,
        94,
        InstallStage::VerifyingInstallation,
        "GPT CRC32, MBR/ASTB 부트로더 및 커널 섹터 무결성 검증 중...",
        "Verifying GPT CRC32, MBR/ASTB bootloader, and kernel sector integrity...",
    );

    // 6a. Primary & Backup GPT headers + partition arrays + IEEE CRC32.
    let (_primary_gpt, _backup_gpt) = verify_gpt_consistency(disk)
        .map_err(|_| InstallError::VerificationFailed("GPT primary/backup CRC32 consistency failed"))?;

    // 6b. LBA 0 ends with 0x55AA and has valid AMBR pointing to `bios_boot_lba` & `stage2_sectors`.
    let mut lba0 = [0u8; SECTOR_SIZE];
    disk.read_sectors(0, &mut lba0)
        .map_err(InstallError::DiskIo)?;
    if lba0[510] != MBR_SIGNATURE[0] || lba0[511] != MBR_SIGNATURE[1] {
        return Err(InstallError::VerificationFailed("LBA 0 missing 0x55AA signature"));
    }
    if lba0[MBR_AMBR_OFFSET..MBR_AMBR_OFFSET + 4] != MBR_AMBR_MAGIC {
        return Err(InstallError::VerificationFailed("LBA 0 missing AMBR magic"));
    }
    let verified_stage2_lba =
        u64::from_le_bytes(lba0[AMBR_OFF_STAGE2_LBA..AMBR_OFF_STAGE2_LBA + 8].try_into().unwrap());
    let verified_stage2_secs = u16::from_le_bytes(
        lba0[AMBR_OFF_STAGE2_SECTORS..AMBR_OFF_STAGE2_SECTORS + 2]
            .try_into()
            .unwrap(),
    );
    if verified_stage2_lba != bios_boot_lba || verified_stage2_secs != stage2_sectors {
        return Err(InstallError::VerificationFailed("LBA 0 AMBR stage2 geometry mismatch"));
    }

    // 6c. LBA 34 (`bios_boot_lba`) has valid ASTB header with matching kernel/initrd LBAs.
    let mut lba34 = [0u8; SECTOR_SIZE];
    disk.read_sectors(bios_boot_lba, &mut lba34)
        .map_err(InstallError::DiskIo)?;
    if lba34[ASTB_OFF_MAGIC..ASTB_OFF_MAGIC + 4] != BIOS_BOOT_HEADER_MAGIC {
        return Err(InstallError::VerificationFailed("LBA 34 missing ASTB magic"));
    }
    let astb_sector_sz =
        u16::from_le_bytes(lba34[ASTB_OFF_SECTOR_SIZE..ASTB_OFF_SECTOR_SIZE + 2].try_into().unwrap());
    let astb_mode = lba34[ASTB_OFF_BOOT_MODE];
    let astb_active = lba34[ASTB_OFF_ACTIVE_SLOT];
    let astb_pending = lba34[ASTB_OFF_PENDING_SLOT];
    let astb_kernel_lba = u64::from_le_bytes(
        lba34[ASTB_OFF_SLOT_A_KERNEL_LBA..ASTB_OFF_SLOT_A_KERNEL_LBA + 8]
            .try_into()
            .unwrap(),
    );
    let astb_kernel_bytes = u32::from_le_bytes(
        lba34[ASTB_OFF_SLOT_A_KERNEL_BYTES..ASTB_OFF_SLOT_A_KERNEL_BYTES + 4]
            .try_into()
            .unwrap(),
    );
    let astb_initrd_lba = u64::from_le_bytes(
        lba34[ASTB_OFF_SLOT_A_INITRD_LBA..ASTB_OFF_SLOT_A_INITRD_LBA + 8]
            .try_into()
            .unwrap(),
    );
    let astb_initrd_bytes = u32::from_le_bytes(
        lba34[ASTB_OFF_SLOT_A_INITRD_BYTES..ASTB_OFF_SLOT_A_INITRD_BYTES + 4]
            .try_into()
            .unwrap(),
    );

    if astb_sector_sz != SECTOR_SIZE as u16
        || astb_mode != BootMode::InstalledDisk as u8
        || astb_active != SLOT_A
        || astb_pending != PENDING_SLOT_NONE
        || astb_kernel_lba != kernel_disk_lba
        || astb_kernel_bytes != kernel_bytes
        || astb_initrd_lba != initrd_disk_lba
        || astb_initrd_bytes != initrd_bytes
    {
        return Err(InstallError::VerificationFailed("LBA 34 ASTB header fields mismatch"));
    }

    // 6d. Verify raw disk bytes at `slot_a_kernel_lba` start with `payload.kernel_elf[..16]`.
    let mut k_sec = [0u8; SECTOR_SIZE];
    disk.read_sectors(astb_kernel_lba, &mut k_sec)
        .map_err(InstallError::DiskIo)?;
    let k_cmp_len = payload.kernel_elf.len().min(16);
    if k_sec[..k_cmp_len] != payload.kernel_elf[..k_cmp_len] {
        return Err(InstallError::VerificationFailed(
            "raw disk bytes at slot_a_kernel_lba do not match KERNEL.ELF",
        ));
    }

    // 6e. If non-empty initrd was written, verify raw disk bytes at `slot_a_initrd_lba` match too.
    if initrd_bytes > 0 {
        let mut i_sec = [0u8; SECTOR_SIZE];
        disk.read_sectors(astb_initrd_lba, &mut i_sec)
            .map_err(InstallError::DiskIo)?;
        let i_cmp_len = payload.initrd_img.len().min(16);
        if i_sec[..i_cmp_len] != payload.initrd_img[..i_cmp_len] {
            return Err(InstallError::VerificationFailed(
                "raw disk bytes at slot_a_initrd_lba do not match INITRD.IMG",
            ));
        }
    }

    emit_progress(
        on_progress,
        100,
        InstallStage::Completed,
        "Astralis OS 1.0 설치 및 무결성 검증이 완료되었습니다!",
        "Astralis OS 1.0 installation and integrity verification complete!",
    );

    Ok(InstallReport {
        bios_boot_lba,
        bios_stage_sectors: stage2_sectors,
        esp_start_lba: layout.esp.start_lba,
        esp_sectors: layout.esp.sector_count,
        root_start_lba: layout.root.start_lba,
        root_sectors: layout.root.sector_count,
        layout,
        kernel_esp_rel_lba: esp_rel_kernel_lba,
        kernel_disk_lba,
        kernel_bytes,
        initrd_esp_rel_lba: esp_rel_initrd_lba,
        initrd_disk_lba,
        initrd_bytes,
        sample_update_installed,
        gpt_verified: true,
        bios_header_verified: true,
        kernel_lba_verified: true,
    })
}

/// Persists updated OOBE user settings (`username`, `hostname`, `language`, `theme`, `auto_update`)
/// onto an already-installed Astralis OS disk (both ESP `BOOT.CFG` and AstralisFS `/etc/*` & `/users/<username>`).
pub fn write_oobe_config_to_disk<D: BlockDevice + ?Sized>(
    disk: &mut D,
    cfg: &InstallConfig,
) -> Result<(), InstallError> {
    if disk.is_read_only() {
        return Err(InstallError::ReadOnlyDisk);
    }

    let tbl = try_parse_partitions(disk).map_err(InstallError::PartitionError)?;
    if tbl.scheme != PartitionScheme::Gpt {
        return Err(InstallError::VerificationFailed("installed disk is not GPT"));
    }

    let esp_entry = tbl
        .entries
        .iter()
        .find(|e| e.kind == PartitionKind::EfiSystem)
        .cloned()
        .ok_or(InstallError::VerificationFailed("EFI System Partition not found"))?;
    let root_entry = tbl
        .entries
        .iter()
        .find(|e| e.kind == PartitionKind::AstralisRoot)
        .cloned()
        .ok_or(InstallError::VerificationFailed("AstralisFS Root Partition not found"))?;

    // 1. Update ESP `/ASTRALIS/BOOT.CFG` default_lang while preserving existing A/B slot state.
    {
        let esp_dev = PartitionBlockDevice::from_entry(BorrowedBlockDevice(disk), &esp_entry)
            .map_err(InstallError::PartitionError)?;
        let mut esp_fs = Fat32Fs::mount(esp_dev).map_err(InstallError::EspFormatError)?;

        let mut boot_cfg = match esp_fs.read_file("/ASTRALIS/BOOT.CFG") {
            Ok(bytes) => core::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| BootSlotConfig::parse(s).ok())
                .unwrap_or_else(|| BootSlotConfig {
                    boot_mode: BootMode::InstalledDisk,
                    ..BootSlotConfig::default()
                }),
            Err(_) => BootSlotConfig {
                boot_mode: BootMode::InstalledDisk,
                ..BootSlotConfig::default()
            },
        };
        boot_cfg.boot_mode = BootMode::InstalledDisk;
        boot_cfg.default_lang = cfg.language;
        esp_fs
            .write_file("/ASTRALIS/BOOT.CFG", boot_cfg.serialize().as_bytes())
            .map_err(InstallError::EspWriteError)?;
        esp_fs.sync().map_err(InstallError::EspWriteError)?;
        let _ = esp_fs.into_device();
    }

    // 2. Update AstralisFS `/etc/*` and ensure `/users/<username>/{Desktop,Documents}` exist.
    {
        let root_dev = PartitionBlockDevice::from_entry(BorrowedBlockDevice(disk), &root_entry)
            .map_err(InstallError::PartitionError)?;
        let mut root_fs = AstralisFs::mount(root_dev).map_err(InstallError::RootFormatError)?;

        let username = cfg.sanitized_username();
        let hostname = cfg.sanitized_hostname();
        let user_desktop = format!("/users/{username}/Desktop");
        let user_docs = format!("/users/{username}/Documents");

        root_fs
            .create_dir_all("/etc")
            .map_err(InstallError::RootWriteError)?;
        root_fs
            .create_dir_all("/var/log")
            .map_err(InstallError::RootWriteError)?;
        root_fs
            .create_dir_all(&user_desktop)
            .map_err(InstallError::RootWriteError)?;
        root_fs
            .create_dir_all(&user_docs)
            .map_err(InstallError::RootWriteError)?;

        write_system_config_files(&mut root_fs, cfg, &username, &hostname)?;
        root_fs.sync().map_err(InstallError::RootWriteError)?;
        let _ = root_fs.into_device();
    }

    disk.flush().map_err(InstallError::DiskIo)?;
    Ok(())
}

fn ensure_lba0_ambr<D: BlockDevice + ?Sized>(
    disk: &mut D,
    stage2_lba: u64,
    stage2_sectors: u16,
) -> Result<(), InstallError> {
    let mut lba0 = [0u8; SECTOR_SIZE];
    disk.read_sectors(0, &mut lba0)
        .map_err(InstallError::DiskIo)?;

    if lba0[MBR_AMBR_OFFSET..MBR_AMBR_OFFSET + 4] != MBR_AMBR_MAGIC {
        return Err(InstallError::InvalidBiosMbr);
    }
    let cur_lba =
        u64::from_le_bytes(lba0[AMBR_OFF_STAGE2_LBA..AMBR_OFF_STAGE2_LBA + 8].try_into().unwrap());
    let cur_secs = u16::from_le_bytes(
        lba0[AMBR_OFF_STAGE2_SECTORS..AMBR_OFF_STAGE2_SECTORS + 2]
            .try_into()
            .unwrap(),
    );

    if cur_lba != stage2_lba || cur_secs != stage2_sectors {
        if !patch_mbr_ambr_header(&mut lba0, stage2_lba, stage2_sectors) {
            return Err(InstallError::InvalidBiosMbr);
        }
        disk.write_sectors(0, &lba0).map_err(InstallError::DiskIo)?;
    }
    Ok(())
}

fn write_system_config_files<FS: FileSystem>(
    root_fs: &mut FS,
    cfg: &InstallConfig,
    username: &str,
    hostname: &str,
) -> Result<(), InstallError> {
    let os_release = format!(
        "NAME=\"Astralis OS\"\nVERSION=\"{ASTRALIS_OS_VERSION}\"\nARCH=\"x86_64\"\n"
    );
    root_fs
        .write_file("/etc/os-release", os_release.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    let hostname_txt = format!("{hostname}\n");
    root_fs
        .write_file("/etc/hostname", hostname_txt.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    let user_cfg = format!(
        "username={username}\nhostname={hostname}\nlang={}\ntimezone={}\n",
        cfg.language.code(),
        cfg.timezone.trim(),
    );
    root_fs
        .write_file("/etc/user.cfg", user_cfg.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    let theme_cfg = format!(
        "theme={}\nblur={DEFAULT_THEME_BLUR}\nopacity={DEFAULT_THEME_OPACITY}\n",
        theme_config_key(cfg.theme),
    );
    root_fs
        .write_file("/etc/theme.cfg", theme_cfg.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    let update_cfg = format!(
        "auto_update={}\nchannel=stable\nurl={DEFAULT_UPDATE_URL}\n",
        if cfg.auto_update { "true" } else { "false" },
    );
    root_fs
        .write_file("/etc/update.cfg", update_cfg.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    let kr_doc_path = format!("/users/{username}/Documents/환영합니다.txt");
    let kr_doc = build_korean_welcome_guide(username, hostname);
    root_fs
        .write_file(&kr_doc_path, kr_doc.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    let en_doc_path = format!("/users/{username}/Documents/Welcome.txt");
    let en_doc = build_english_welcome_guide(username, hostname);
    root_fs
        .write_file(&en_doc_path, en_doc.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    // Ensure basic boot log placeholder exists inside `/var/log`.
    let install_log = format!(
        "Astralis OS {ASTRALIS_OS_VERSION} installed for user '{username}' on '{hostname}' (theme={}, lang={})\n",
        theme_config_key(cfg.theme),
        cfg.language.code(),
    );
    root_fs
        .write_file("/var/log/install.log", install_log.as_bytes())
        .map_err(InstallError::RootWriteError)?;

    Ok(())
}
