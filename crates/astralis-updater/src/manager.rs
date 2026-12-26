//! A/B atomic slot update state machine, semantic version comparator,
//! abstract [`BootSlotStorage`] persistence trait, Legacy BIOS header patcher,
//! and bootloader watchdog rollback simulator.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

use astralis_abi::{BootConfigError, BootSlotConfig, UpdateManifest, UpdateStatus, SLOT_A, SLOT_B};

use crate::bundle::{
    parse_manifest_bytes, verify_manifest_signature, verify_payload_checksum, AupdPackage,
    BundleError,
};
use crate::ed25519::{ASTRALIS_UPDATE_PUBKEY, PUBLIC_KEY_LEN};

/// Default watchdog boot attempt budget granted to a newly staged pending slot.
pub const DEFAULT_BOOT_ATTEMPTS: u8 = 2;

/// Canonical ESP-relative path to `BOOT.CFG`.
pub const ESP_BOOT_CFG_PATH: &str = "ASTRALIS/BOOT.CFG";

/// Legacy BIOS stage header byte offset inside `bios_stage.bin` (matches `boot-bios`).
pub const BIOS_BOOT_HEADER_OFFSET: usize = 0x0008;

/// Legacy BIOS stage header magic (`"ASTB"`).
pub const BIOS_BOOT_HEADER_MAGIC: [u8; 4] = *b"ASTB";

/// Sentinel encoding `pending_slot = None` in `BiosBootHeader`.
pub const BIOS_PENDING_SLOT_NONE: u8 = 0xFF;

/// Errors returned by the Astralis A/B auto-update engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Bundle(BundleError),
    BootConfig(BootConfigError),
    InvalidVersion(String),
    IncompatibleVersion {
        current: String,
        required: String,
    },
    EmptyPayload,
    InvalidSlot(u8),
    StorageIo(String),
    InvalidBiosHeader,
}

impl From<BundleError> for UpdateError {
    fn from(err: BundleError) -> Self {
        Self::Bundle(err)
    }
}

impl From<BootConfigError> for UpdateError {
    fn from(err: BootConfigError) -> Self {
        Self::BootConfig(err)
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bundle(e) => write!(f, "{e}"),
            Self::BootConfig(e) => write!(f, "BOOT.CFG error: {e}"),
            Self::InvalidVersion(v) => write!(f, "invalid semantic version '{v}'"),
            Self::IncompatibleVersion { current, required } => write!(
                f,
                "current version {current} is below min_compatible_version {required}"
            ),
            Self::EmptyPayload => write!(f, "update kernel payload is empty"),
            Self::InvalidSlot(s) => write!(f, "invalid A/B slot identifier {s}"),
            Self::StorageIo(msg) => write!(f, "boot slot storage I/O error: {msg}"),
            Self::InvalidBiosHeader => write!(f, "invalid Legacy BIOS ASTB boot header"),
        }
    }
}

// ============================================================================
// Semantic Versioning (SemVer 2.0.0)
// ============================================================================

/// Parsed SemVer 2.0.0 version (`MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub pre_release: Option<String>,
}

impl SemVer {
    /// Parses a semantic version string (with optional leading `v`/`V` and `+build` metadata).
    pub fn parse(input: &str) -> Result<Self, UpdateError> {
        let trimmed = input.trim();
        let s = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);

        // Strip optional +build metadata (ignored in SemVer precedence).
        let without_build = s.split_once('+').map_or(s, |(left, _)| left);
        let (core_part, pre_release) = match without_build.split_once('-') {
            Some((c, pre)) => {
                if pre.is_empty() {
                    return Err(UpdateError::InvalidVersion(input.to_string()));
                }
                (c, Some(pre.to_string()))
            }
            None => (without_build, None),
        };

        let mut parts = core_part.split('.');
        let major_s = parts
            .next()
            .ok_or_else(|| UpdateError::InvalidVersion(input.to_string()))?;
        let minor_s = parts
            .next()
            .ok_or_else(|| UpdateError::InvalidVersion(input.to_string()))?;
        let patch_s = parts
            .next()
            .ok_or_else(|| UpdateError::InvalidVersion(input.to_string()))?;
        if parts.next().is_some() {
            return Err(UpdateError::InvalidVersion(input.to_string()));
        }

        let major = parse_semver_num(major_s, input)?;
        let minor = parse_semver_num(minor_s, input)?;
        let patch = parse_semver_num(patch_s, input)?;

        Ok(Self {
            major,
            minor,
            patch,
            pre_release,
        })
    }
}

fn parse_semver_num(part: &str, full: &str) -> Result<u32, UpdateError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdateError::InvalidVersion(full.to_string()));
    }
    part.parse::<u32>()
        .map_err(|_| UpdateError::InvalidVersion(full.to_string()))
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.pre_release, &other.pre_release) {
                (None, None) => Ordering::Equal,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => pa.cmp(pb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Returns `true` if semantic version `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> Result<bool, UpdateError> {
    Ok(SemVer::parse(candidate)? > SemVer::parse(current)?)
}

// ============================================================================
// Abstract Boot Slot Storage & Legacy BIOS Synchronization
// ============================================================================

/// Kind of boot payload stored inside an A/B slot directory (`ASTRALIS/SLOT_{A,B}/`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotPayloadKind {
    Kernel,
    Initrd,
}

impl SlotPayloadKind {
    /// Returns the ESP-relative FAT32 path for this payload in `slot`.
    pub const fn esp_path(self, slot: u8) -> &'static str {
        match (self, slot == SLOT_B) {
            (Self::Kernel, false) => "ASTRALIS/SLOT_A/KERNEL.ELF",
            (Self::Kernel, true) => "ASTRALIS/SLOT_B/KERNEL.ELF",
            (Self::Initrd, false) => "ASTRALIS/SLOT_A/INITRD.IMG",
            (Self::Initrd, true) => "ASTRALIS/SLOT_B/INITRD.IMG",
        }
    }

    /// Returns the kernel VFS path for this payload in `slot`.
    pub const fn vfs_path(self, slot: u8) -> &'static str {
        match (self, slot == SLOT_B) {
            (Self::Kernel, false) => "/boot/ASTRALIS/SLOT_A/KERNEL.ELF",
            (Self::Kernel, true) => "/boot/ASTRALIS/SLOT_B/KERNEL.ELF",
            (Self::Initrd, false) => "/boot/ASTRALIS/SLOT_A/INITRD.IMG",
            (Self::Initrd, true) => "/boot/ASTRALIS/SLOT_B/INITRD.IMG",
        }
    }
}

/// Physical contiguous disk location of a written slot file, used to update
/// Legacy BIOS `BiosBootHeader` LBA pointers after `astralis-fs`'s `write_file_contiguous`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotWriteLocation {
    pub start_lba: u64,
    pub byte_len: u32,
}

/// Metadata passed to [`BootSlotStorage::update_bios_header`] to keep the Legacy BIOS
/// `BiosBootHeader` synchronized with UEFI `ASTRALIS/BOOT.CFG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BiosSlotUpdate {
    pub active_slot: u8,
    pub pending_slot: Option<u8>,
    pub boot_attempts: u8,
    pub updated_slot: Option<u8>,
    pub kernel_location: Option<SlotWriteLocation>,
    pub initrd_location: Option<SlotWriteLocation>,
    pub clear_initrd: bool,
}

/// Patches a raw `bios_stage.bin` sector buffer (at offset `0x0008`, magic `"ASTB"`)
/// in place with updated A/B slot state and optional contiguous physical LBAs.
pub fn patch_bios_boot_header(
    stage2_buf: &mut [u8],
    update: &BiosSlotUpdate,
) -> Result<(), UpdateError> {
    const MIN_LEN: usize = BIOS_BOOT_HEADER_OFFSET + 60; // 0x0044
    if stage2_buf.len() < MIN_LEN
        || stage2_buf[BIOS_BOOT_HEADER_OFFSET..BIOS_BOOT_HEADER_OFFSET + 4]
            != BIOS_BOOT_HEADER_MAGIC
    {
        return Err(UpdateError::InvalidBiosHeader);
    }

    stage2_buf[0x0011] = if update.active_slot == SLOT_B {
        SLOT_B
    } else {
        SLOT_A
    };
    stage2_buf[0x0012] = match update.pending_slot {
        Some(SLOT_A) => SLOT_A,
        Some(SLOT_B) => SLOT_B,
        _ => BIOS_PENDING_SLOT_NONE,
    };
    stage2_buf[0x0013] = update.boot_attempts;

    if let Some(slot) = update.updated_slot {
        let (k_lba_off, k_len_off, i_lba_off, i_len_off) = if slot == SLOT_B {
            (0x002Cusize, 0x0034usize, 0x0038usize, 0x0040usize)
        } else {
            (0x0014usize, 0x001Cusize, 0x0020usize, 0x0028usize)
        };

        if let Some(kloc) = update.kernel_location {
            stage2_buf[k_lba_off..k_lba_off + 8].copy_from_slice(&kloc.start_lba.to_le_bytes());
            stage2_buf[k_len_off..k_len_off + 4].copy_from_slice(&kloc.byte_len.to_le_bytes());
        }
        if let Some(iloc) = update.initrd_location {
            stage2_buf[i_lba_off..i_lba_off + 8].copy_from_slice(&iloc.start_lba.to_le_bytes());
            stage2_buf[i_len_off..i_len_off + 4].copy_from_slice(&iloc.byte_len.to_le_bytes());
        } else if update.clear_initrd {
            stage2_buf[i_lba_off..i_lba_off + 8].copy_from_slice(&0u64.to_le_bytes());
            stage2_buf[i_len_off..i_len_off + 4].copy_from_slice(&0u32.to_le_bytes());
        }
    }

    Ok(())
}

/// Abstract persistent boot slot storage trait.
///
/// Designed to bind directly to `astralis-fs`'s FAT32 ESP (`write_file_contiguous`
/// returning the starting physical LBA) and optional GPT BIOS Boot Partition header,
/// while supporting deterministic in-memory simulation via [`MemoryBootSlotStorage`].
pub trait BootSlotStorage {
    /// Reads `/ASTRALIS/BOOT.CFG` as UTF-8 text.
    fn read_boot_cfg(&mut self) -> Result<String, UpdateError>;

    /// Atomically writes `/ASTRALIS/BOOT.CFG` and flushes to persistent storage.
    fn write_boot_cfg_atomic(&mut self, contents: &str) -> Result<(), UpdateError>;

    /// Writes `KERNEL.ELF` or `INITRD.IMG` contiguously into `slot` (`SLOT_A` or `SLOT_B`).
    ///
    /// Returns `Ok(Some(SlotWriteLocation))` when the backend supplies a contiguous
    /// physical LBA (for Legacy BIOS synchronization), or `Ok(None)` otherwise.
    fn write_slot_file(
        &mut self,
        slot: u8,
        kind: SlotPayloadKind,
        data: &[u8],
    ) -> Result<Option<SlotWriteLocation>, UpdateError>;

    /// Optional hook invoked when the new update does not ship an initrd so any stale
    /// `INITRD.IMG` in the target slot can be removed.
    fn remove_slot_file(&mut self, _slot: u8, _kind: SlotPayloadKind) -> Result<(), UpdateError> {
        Ok(())
    }

    /// Optional hook to synchronize the Legacy BIOS `BiosBootHeader` on dual-boot disks.
    fn update_bios_header(&mut self, _update: &BiosSlotUpdate) -> Result<(), UpdateError> {
        Ok(())
    }
}

/// In-memory [`BootSlotStorage`] implementation with simulated contiguous LBA allocation,
/// Legacy BIOS `ASTB` header synchronization, and write counters for verification/testing.
#[derive(Debug, Clone)]
pub struct MemoryBootSlotStorage {
    pub boot_cfg: Option<String>,
    pub slot_a_kernel: Option<Vec<u8>>,
    pub slot_a_initrd: Option<Vec<u8>>,
    pub slot_b_kernel: Option<Vec<u8>>,
    pub slot_b_initrd: Option<Vec<u8>>,
    pub bios_stage_sector: Vec<u8>,
    pub last_bios_update: Option<BiosSlotUpdate>,
    pub next_lba: u64,
    pub slot_write_count: usize,
    pub boot_cfg_write_count: usize,
    pub bios_update_count: usize,
}

impl MemoryBootSlotStorage {
    /// Creates an initialized in-memory storage preloaded with `initial_cfg` and a
    /// valid 512-byte Legacy BIOS `ASTB` stage header sector.
    pub fn new(initial_cfg: &BootSlotConfig) -> Self {
        let mut bios_stage_sector = vec![0u8; 512];
        bios_stage_sector[BIOS_BOOT_HEADER_OFFSET..BIOS_BOOT_HEADER_OFFSET + 4]
            .copy_from_slice(&BIOS_BOOT_HEADER_MAGIC);
        bios_stage_sector[0x000C..0x000E].copy_from_slice(&1u16.to_le_bytes());
        bios_stage_sector[0x000E..0x0010].copy_from_slice(&512u16.to_le_bytes());
        bios_stage_sector[0x0010] = initial_cfg.boot_mode as u8;
        bios_stage_sector[0x0011] = initial_cfg.active_slot;
        bios_stage_sector[0x0012] = initial_cfg.pending_slot.unwrap_or(BIOS_PENDING_SLOT_NONE);
        bios_stage_sector[0x0013] = initial_cfg.boot_attempts;

        Self {
            boot_cfg: Some(initial_cfg.serialize()),
            slot_a_kernel: None,
            slot_a_initrd: None,
            slot_b_kernel: None,
            slot_b_initrd: None,
            bios_stage_sector,
            last_bios_update: None,
            next_lba: 4096,
            slot_write_count: 0,
            boot_cfg_write_count: 0,
            bios_update_count: 0,
        }
    }

    /// Returns the stored kernel bytes for `slot`.
    pub fn slot_kernel(&self, slot: u8) -> Option<&[u8]> {
        if slot == SLOT_B {
            self.slot_b_kernel.as_deref()
        } else {
            self.slot_a_kernel.as_deref()
        }
    }

    /// Returns the stored initrd bytes for `slot`.
    pub fn slot_initrd(&self, slot: u8) -> Option<&[u8]> {
        if slot == SLOT_B {
            self.slot_b_initrd.as_deref()
        } else {
            self.slot_a_initrd.as_deref()
        }
    }
}

impl BootSlotStorage for MemoryBootSlotStorage {
    fn read_boot_cfg(&mut self) -> Result<String, UpdateError> {
        self.boot_cfg
            .clone()
            .ok_or_else(|| UpdateError::StorageIo(String::from("BOOT.CFG not found")))
    }

    fn write_boot_cfg_atomic(&mut self, contents: &str) -> Result<(), UpdateError> {
        self.boot_cfg = Some(contents.to_string());
        self.boot_cfg_write_count += 1;
        Ok(())
    }

    fn write_slot_file(
        &mut self,
        slot: u8,
        kind: SlotPayloadKind,
        data: &[u8],
    ) -> Result<Option<SlotWriteLocation>, UpdateError> {
        if slot != SLOT_A && slot != SLOT_B {
            return Err(UpdateError::InvalidSlot(slot));
        }
        let start_lba = self.next_lba;
        let sectors = ((data.len() as u64) + 511) / 512;
        self.next_lba = self.next_lba.saturating_add(sectors.max(1));

        match (slot, kind) {
            (SLOT_A, SlotPayloadKind::Kernel) => self.slot_a_kernel = Some(data.to_vec()),
            (SLOT_A, SlotPayloadKind::Initrd) => self.slot_a_initrd = Some(data.to_vec()),
            (SLOT_B, SlotPayloadKind::Kernel) => self.slot_b_kernel = Some(data.to_vec()),
            (SLOT_B, SlotPayloadKind::Initrd) => self.slot_b_initrd = Some(data.to_vec()),
            _ => unreachable!(),
        }
        self.slot_write_count += 1;

        let byte_len = u32::try_from(data.len()).unwrap_or(u32::MAX);
        Ok(Some(SlotWriteLocation {
            start_lba,
            byte_len,
        }))
    }

    fn remove_slot_file(&mut self, slot: u8, kind: SlotPayloadKind) -> Result<(), UpdateError> {
        match (slot, kind) {
            (SLOT_A, SlotPayloadKind::Kernel) => self.slot_a_kernel = None,
            (SLOT_A, SlotPayloadKind::Initrd) => self.slot_a_initrd = None,
            (SLOT_B, SlotPayloadKind::Kernel) => self.slot_b_kernel = None,
            (SLOT_B, SlotPayloadKind::Initrd) => self.slot_b_initrd = None,
            _ => return Err(UpdateError::InvalidSlot(slot)),
        }
        Ok(())
    }

    fn update_bios_header(&mut self, update: &BiosSlotUpdate) -> Result<(), UpdateError> {
        patch_bios_boot_header(&mut self.bios_stage_sector, update)?;
        self.last_bios_update = Some(*update);
        self.bios_update_count += 1;
        Ok(())
    }
}

// ============================================================================
// Bootloader Decision Simulator & A/B Update State Machine
// ============================================================================

/// Result of simulating the bootloader's A/B slot selection & watchdog countdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootDecision {
    /// Slot selected to boot (`SLOT_A` or `SLOT_B`).
    pub selected_slot: u8,
    /// `true` if `pending_slot` exhausted `boot_attempts == 0` and rolled back to `active_slot`.
    pub fallback_triggered: bool,
    /// Remaining `boot_attempts` value after the bootloader decision.
    pub remaining_attempts: u8,
    /// Semantic version installed in `selected_slot`.
    pub version: String,
}

/// Parses a signed manifest (JSON or `key=value`), verifies its Ed25519 signature against
/// `pubkey`, validates `min_compatible_version`, and compares semantic versions against
/// `current_version`.
///
/// Returns:
/// - `Ok(Some(manifest))` if a valid newer update is available
/// - `Ok(None)` if `current_version` is already up to date (`>= manifest.version`)
/// - `Err(UpdateError)` if the manifest is malformed, has an invalid signature, or is incompatible
pub fn parse_manifest_and_check(
    current_version: &str,
    manifest_bytes: &[u8],
    pubkey: &[u8; PUBLIC_KEY_LEN],
) -> Result<Option<UpdateManifest>, UpdateError> {
    let manifest = parse_manifest_bytes(manifest_bytes)?;
    verify_manifest_signature(&manifest, pubkey)?;

    let current = SemVer::parse(current_version)?;
    let candidate = SemVer::parse(&manifest.version)?;

    if !manifest.min_compatible_version.is_empty() {
        let min_req = SemVer::parse(&manifest.min_compatible_version)?;
        if current < min_req {
            return Err(UpdateError::IncompatibleVersion {
                current: current_version.to_string(),
                required: manifest.min_compatible_version.clone(),
            });
        }
    }

    if candidate > current {
        Ok(Some(manifest))
    } else {
        Ok(None)
    }
}

/// Verifies and atomically stages an update onto the inactive A/B slot.
///
/// Safety guarantees:
/// 1. Verifies Ed25519 signature and SHA-256 checksums of `payload_kernel` (and
///    `payload_initrd` if present) **before** touching any disk slot or `BOOT.CFG`.
/// 2. Writes kernel/initrd only to the inactive target slot (`SLOT_A -> SLOT_B` or
///    `SLOT_B -> SLOT_A`).
/// 3. Updates `BOOT.CFG` atomically (`pending_slot = Some(target)`, `boot_attempts = 2`,
///    target slot version updated) and synchronizes the optional Legacy BIOS header.
/// 4. Returns [`UpdateStatus::ReadyToReboot`].
pub fn apply_verified_update<S: BootSlotStorage>(
    storage: &mut S,
    current_cfg: &mut BootSlotConfig,
    payload_kernel: &[u8],
    payload_initrd: Option<&[u8]>,
    manifest: &UpdateManifest,
    pubkey: &[u8; PUBLIC_KEY_LEN],
) -> Result<UpdateStatus, UpdateError> {
    apply_verified_update_with_attempts(
        storage,
        current_cfg,
        payload_kernel,
        payload_initrd,
        manifest,
        pubkey,
        DEFAULT_BOOT_ATTEMPTS,
    )
}

fn verify_update_inputs(
    current_cfg: &BootSlotConfig,
    payload_kernel: &[u8],
    payload_initrd: Option<&[u8]>,
    manifest: &UpdateManifest,
    pubkey: &[u8; PUBLIC_KEY_LEN],
) -> Result<(), UpdateError> {
    if payload_kernel.is_empty() {
        return Err(UpdateError::EmptyPayload);
    }

    let _ = SemVer::parse(&manifest.version)?;
    if !manifest.min_compatible_version.is_empty() {
        let active_ver_str = current_cfg.version_for_slot(current_cfg.active_slot);
        let active_ver = SemVer::parse(active_ver_str)?;
        let min_req = SemVer::parse(&manifest.min_compatible_version)?;
        if active_ver < min_req {
            return Err(UpdateError::IncompatibleVersion {
                current: active_ver_str.to_string(),
                required: manifest.min_compatible_version.clone(),
            });
        }
    }

    verify_manifest_signature(manifest, pubkey)?;
    verify_payload_checksum(manifest, payload_kernel, payload_initrd)?;
    Ok(())
}

fn stage_verified_payload<S: BootSlotStorage>(
    storage: &mut S,
    current_cfg: &mut BootSlotConfig,
    payload_kernel: &[u8],
    payload_initrd: Option<&[u8]>,
    manifest: &UpdateManifest,
    boot_attempts: u8,
) -> Result<UpdateStatus, UpdateError> {
    let target_slot = current_cfg.inactive_slot();

    let kernel_location =
        storage.write_slot_file(target_slot, SlotPayloadKind::Kernel, payload_kernel)?;
    let (initrd_location, clear_initrd) = match payload_initrd {
        Some(initrd_bytes) => (
            storage.write_slot_file(target_slot, SlotPayloadKind::Initrd, initrd_bytes)?,
            false,
        ),
        None => {
            storage.remove_slot_file(target_slot, SlotPayloadKind::Initrd)?;
            (None, true)
        }
    };

    let mut next_cfg = current_cfg.clone();
    next_cfg.stage_update(target_slot, &manifest.version, boot_attempts);
    let serialized = next_cfg.serialize();
    storage.write_boot_cfg_atomic(&serialized)?;

    let bios_update = BiosSlotUpdate {
        active_slot: next_cfg.active_slot,
        pending_slot: next_cfg.pending_slot,
        boot_attempts: next_cfg.boot_attempts,
        updated_slot: Some(target_slot),
        kernel_location,
        initrd_location,
        clear_initrd,
    };
    storage.update_bios_header(&bios_update)?;

    *current_cfg = next_cfg;

    Ok(UpdateStatus::ReadyToReboot {
        target_slot,
        new_version: manifest.version.clone(),
    })
}

fn apply_verified_update_with_attempts<S: BootSlotStorage>(
    storage: &mut S,
    current_cfg: &mut BootSlotConfig,
    payload_kernel: &[u8],
    payload_initrd: Option<&[u8]>,
    manifest: &UpdateManifest,
    pubkey: &[u8; PUBLIC_KEY_LEN],
    boot_attempts: u8,
) -> Result<UpdateStatus, UpdateError> {
    verify_update_inputs(current_cfg, payload_kernel, payload_initrd, manifest, pubkey)?;
    stage_verified_payload(
        storage,
        current_cfg,
        payload_kernel,
        payload_initrd,
        manifest,
        boot_attempts,
    )
}

/// Parses and verifies a signed `.aupd` package and atomically applies it to the
/// inactive A/B slot.
pub fn apply_verified_aupd<S: BootSlotStorage>(
    storage: &mut S,
    current_cfg: &mut BootSlotConfig,
    aupd_bytes: &[u8],
    pubkey: &[u8; PUBLIC_KEY_LEN],
) -> Result<UpdateStatus, UpdateError> {
    let pkg = AupdPackage::parse_and_verify(aupd_bytes, pubkey)?;
    apply_verified_update(
        storage,
        current_cfg,
        pkg.kernel,
        pkg.initrd,
        &pkg.manifest,
        pubkey,
    )
}

/// Confirms a healthy boot of the currently pending update slot once the desktop
/// initializes cleanly.
///
/// Promotes `pending_slot` to `active_slot`, clears `pending_slot = None`, resets
/// `boot_attempts = 0`, writes `BOOT.CFG` atomically, and updates the optional BIOS
/// header. Returns `Ok(true)` if a promotion occurred, or `Ok(false)` if no update
/// was pending.
pub fn confirm_successful_boot<S: BootSlotStorage>(
    storage: &mut S,
    current_cfg: &mut BootSlotConfig,
) -> Result<bool, UpdateError> {
    let Some(pending) = current_cfg.pending_slot else {
        return Ok(false);
    };
    confirm_boot_for_slot(storage, current_cfg, pending)
}

/// Confirms a healthy boot specifically for `booted_slot` (from `BootInfo::active_slot`).
///
/// Only promotes if `current_cfg.pending_slot == Some(booted_slot)`, preventing a
/// rollback boot into the old slot from mistakenly promoting a failed pending slot.
pub fn confirm_boot_for_slot<S: BootSlotStorage>(
    storage: &mut S,
    current_cfg: &mut BootSlotConfig,
    booted_slot: u8,
) -> Result<bool, UpdateError> {
    let mut next_cfg = current_cfg.clone();
    if !next_cfg.confirm_boot(booted_slot) {
        return Ok(false);
    }

    let serialized = next_cfg.serialize();
    storage.write_boot_cfg_atomic(&serialized)?;

    let bios_update = BiosSlotUpdate {
        active_slot: next_cfg.active_slot,
        pending_slot: None,
        boot_attempts: 0,
        updated_slot: None,
        kernel_location: None,
        initrd_location: None,
        clear_initrd: false,
    };
    storage.update_bios_header(&bios_update)?;

    *current_cfg = next_cfg;
    Ok(true)
}

/// Mirrors the UEFI/BIOS bootloader A/B watchdog decision & automatic rollback logic:
/// - If `pending_slot` is set and `boot_attempts > 0`: decrements `boot_attempts` and
///   selects `pending_slot` (`fallback_triggered = false`).
/// - If `pending_slot` is set and `boot_attempts == 0`: clears `pending_slot` and rolls
///   back to `active_slot` (`fallback_triggered = true`).
/// - Otherwise selects `active_slot` (`fallback_triggered = false`).
pub fn simulate_boot_decision(cfg: &mut BootSlotConfig) -> BootDecision {
    let (selected_slot, fallback_triggered) = cfg.select_boot_slot();
    let version = cfg.version_for_slot(selected_slot).to_string();
    BootDecision {
        selected_slot,
        fallback_triggered,
        remaining_attempts: cfg.boot_attempts,
        version,
    }
}

/// Simulates a complete bootloader power-on cycle against `storage`: reads `BOOT.CFG`,
/// runs [`simulate_boot_decision`], and persists the updated watchdog/rollback state back
/// to `BOOT.CFG` and the optional BIOS header.
pub fn simulate_boot_with_storage<S: BootSlotStorage>(
    storage: &mut S,
) -> Result<(BootSlotConfig, BootDecision), UpdateError> {
    let raw_cfg = storage.read_boot_cfg()?;
    let mut cfg = BootSlotConfig::parse(&raw_cfg)?;
    let before = cfg.clone();
    let decision = simulate_boot_decision(&mut cfg);

    if cfg != before {
        storage.write_boot_cfg_atomic(&cfg.serialize())?;
        let bios_update = BiosSlotUpdate {
            active_slot: cfg.active_slot,
            pending_slot: cfg.pending_slot,
            boot_attempts: cfg.boot_attempts,
            updated_slot: None,
            kernel_location: None,
            initrd_location: None,
            clear_initrd: false,
        };
        storage.update_bios_header(&bios_update)?;
    }

    Ok((cfg, decision))
}

/// Stateful A/B automatic update engine tracking live [`UpdateStatus`] for the UI
/// (`aero-desktop` / `aero-apps` Settings -> System Update) and kernel orchestration loop.
#[derive(Debug, Clone)]
pub struct UpdateManager {
    pubkey: [u8; PUBLIC_KEY_LEN],
    status: UpdateStatus,
    boot_attempts_budget: u8,
}

impl Default for UpdateManager {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateManager {
    /// Creates an [`UpdateManager`] pinned to the embedded [`ASTRALIS_UPDATE_PUBKEY`].
    pub const fn new() -> Self {
        Self::with_pubkey(ASTRALIS_UPDATE_PUBKEY)
    }

    /// Creates an [`UpdateManager`] pinned to a custom 32-byte Ed25519 release public key.
    pub const fn with_pubkey(pubkey: [u8; PUBLIC_KEY_LEN]) -> Self {
        Self {
            pubkey,
            status: UpdateStatus::Idle,
            boot_attempts_budget: DEFAULT_BOOT_ATTEMPTS,
        }
    }

    /// Returns the pinned Ed25519 release verification public key.
    pub const fn pubkey(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.pubkey
    }

    /// Returns the current updater state machine status.
    pub fn status(&self) -> &UpdateStatus {
        &self.status
    }

    /// Updates download progress in the UI state machine (`0..=100`).
    pub fn set_download_progress(&mut self, percent: u8) {
        self.status = UpdateStatus::Downloading {
            progress_percent: percent.min(100),
        };
    }

    /// Resets the updater status back to [`UpdateStatus::Idle`].
    pub fn reset(&mut self) {
        self.status = UpdateStatus::Idle;
    }

    /// Checks a fetched manifest against `current_version` and transitions `self.status`.
    pub fn check_manifest(
        &mut self,
        current_version: &str,
        manifest_bytes: &[u8],
    ) -> Result<Option<UpdateManifest>, UpdateError> {
        self.status = UpdateStatus::Checking;
        match parse_manifest_and_check(current_version, manifest_bytes, &self.pubkey) {
            Ok(Some(manifest)) => {
                self.status = UpdateStatus::Available(manifest.clone());
                Ok(Some(manifest))
            }
            Ok(None) => {
                self.status = UpdateStatus::UpToDate {
                    current_version: current_version.to_string(),
                };
                Ok(None)
            }
            Err(err) => {
                self.status = UpdateStatus::Failed(err.to_string());
                Err(err)
            }
        }
    }

    /// Verifies and stages a downloaded `(payload_kernel, payload_initrd, manifest)` update,
    /// updating `self.status` across verification, staging, and ready-to-reboot phases.
    pub fn apply_update<S: BootSlotStorage>(
        &mut self,
        storage: &mut S,
        current_cfg: &mut BootSlotConfig,
        payload_kernel: &[u8],
        payload_initrd: Option<&[u8]>,
        manifest: &UpdateManifest,
    ) -> Result<UpdateStatus, UpdateError> {
        self.status = UpdateStatus::Verifying;
        if let Err(err) =
            verify_update_inputs(current_cfg, payload_kernel, payload_initrd, manifest, &self.pubkey)
        {
            self.status = UpdateStatus::Failed(err.to_string());
            return Err(err);
        }

        let target_slot = current_cfg.inactive_slot();
        self.status = UpdateStatus::StagingToSlot {
            target_slot,
            progress_percent: 0,
        };

        match stage_verified_payload(
            storage,
            current_cfg,
            payload_kernel,
            payload_initrd,
            manifest,
            self.boot_attempts_budget,
        ) {
            Ok(ready) => {
                self.status = ready.clone();
                Ok(ready)
            }
            Err(err) => {
                self.status = UpdateStatus::Failed(err.to_string());
                Err(err)
            }
        }
    }

    /// Parses, verifies, and stages an offline/online `.aupd` package bundle.
    pub fn apply_aupd<S: BootSlotStorage>(
        &mut self,
        storage: &mut S,
        current_cfg: &mut BootSlotConfig,
        aupd_bytes: &[u8],
    ) -> Result<UpdateStatus, UpdateError> {
        self.status = UpdateStatus::Verifying;
        let pkg = match AupdPackage::parse_and_verify(aupd_bytes, &self.pubkey) {
            Ok(p) => p,
            Err(err) => {
                let ue = UpdateError::from(err);
                self.status = UpdateStatus::Failed(ue.to_string());
                return Err(ue);
            }
        };
        self.apply_update(storage, current_cfg, pkg.kernel, pkg.initrd, &pkg.manifest)
    }

    /// Confirms the currently booted pending update slot.
    pub fn confirm_boot<S: BootSlotStorage>(
        &mut self,
        storage: &mut S,
        current_cfg: &mut BootSlotConfig,
    ) -> Result<bool, UpdateError> {
        confirm_successful_boot(storage, current_cfg)
    }

    /// Associated wrapper around [`parse_manifest_and_check`].
    pub fn parse_manifest_and_check(
        current_version: &str,
        manifest_bytes: &[u8],
        pubkey: &[u8; PUBLIC_KEY_LEN],
    ) -> Result<Option<UpdateManifest>, UpdateError> {
        parse_manifest_and_check(current_version, manifest_bytes, pubkey)
    }

    /// Associated wrapper around [`apply_verified_update`].
    pub fn apply_verified_update<S: BootSlotStorage>(
        storage: &mut S,
        current_cfg: &mut BootSlotConfig,
        payload_kernel: &[u8],
        payload_initrd: Option<&[u8]>,
        manifest: &UpdateManifest,
        pubkey: &[u8; PUBLIC_KEY_LEN],
    ) -> Result<UpdateStatus, UpdateError> {
        apply_verified_update(
            storage,
            current_cfg,
            payload_kernel,
            payload_initrd,
            manifest,
            pubkey,
        )
    }

    /// Associated wrapper around [`confirm_successful_boot`].
    pub fn confirm_successful_boot<S: BootSlotStorage>(
        storage: &mut S,
        current_cfg: &mut BootSlotConfig,
    ) -> Result<bool, UpdateError> {
        confirm_successful_boot(storage, current_cfg)
    }

    /// Associated wrapper around [`simulate_boot_decision`].
    pub fn simulate_boot_decision(cfg: &mut BootSlotConfig) -> BootDecision {
        simulate_boot_decision(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::{
        serialize_manifest_json, serialize_manifest_kv, sign_manifest_for_payload,
    };
    use crate::ed25519::dev_signing::ASTRALIS_DEV_SIGNING_SEED;
    use astralis_abi::{BootMode, Language};

    fn make_signed_release(
        version: &str,
        min_compat: &str,
        kernel: &[u8],
        initrd: Option<&[u8]>,
    ) -> UpdateManifest {
        let mut m = UpdateManifest {
            version: version.to_string(),
            channel: String::from("stable"),
            release_date: String::from("2026-12-26"),
            release_notes_ko: alloc::format!("Astralis OS {version} 보안 및 안정성 업데이트"),
            release_notes_en: alloc::format!("Astralis OS {version} security & stability update"),
            package_url: alloc::format!("https://updates.astralis.os/{version}/astralis.aupd"),
            package_size: 0,
            sha256_hex: String::new(),
            signature_hex: String::new(),
            min_compatible_version: min_compat.to_string(),
        };
        sign_manifest_for_payload(&ASTRALIS_DEV_SIGNING_SEED, &mut m, kernel, initrd);
        m
    }

    fn base_installed_config() -> BootSlotConfig {
        BootSlotConfig {
            active_slot: SLOT_A,
            pending_slot: None,
            boot_attempts: 0,
            slot_a_version: String::from("1.0.0"),
            slot_b_version: String::from("1.0.0"),
            boot_mode: BootMode::InstalledDisk,
            default_lang: Language::Korean,
        }
    }

    #[test]
    fn semver_ordering_and_validation() {
        assert!(is_newer_version("1.0.0", "1.1.0").unwrap());
        assert!(is_newer_version("1.1.0", "1.10.0").unwrap());
        assert!(is_newer_version("1.9.9", "2.0.0").unwrap());
        assert!(is_newer_version("1.1.0-rc.1", "1.1.0").unwrap());
        assert!(is_newer_version("1.1.0-beta.2", "1.1.0-beta.10").unwrap());
        assert!(!is_newer_version("1.1.0", "1.1.0").unwrap());
        assert!(!is_newer_version("1.2.0", "1.1.9").unwrap());
        assert!(SemVer::parse("not-a-version").is_err());
        assert!(SemVer::parse("1.2").is_err());
    }

    #[test]
    fn manifest_check_supports_json_kv_version_check_and_rejects_forgery() {
        let kernel = b"\x7fELF-kernel-1.1.0";
        let manifest = make_signed_release("1.1.0", "1.0.0", kernel, None);

        // JSON check: 1.0.0 -> 1.1.0 available
        let json = serialize_manifest_json(&manifest);
        let found = parse_manifest_and_check("1.0.0", json.as_bytes(), &ASTRALIS_UPDATE_PUBKEY)
            .expect("valid manifest should verify");
        assert_eq!(found, Some(manifest.clone()));

        // key=value check: already at 1.1.0 -> UpToDate (None)
        let kv = serialize_manifest_kv(&manifest);
        let up_to_date = parse_manifest_and_check("1.1.0", kv.as_bytes(), &ASTRALIS_UPDATE_PUBKEY)
            .expect("same version should return Ok(None)");
        assert_eq!(up_to_date, None);

        // min_compatible_version check
        let v2 = make_signed_release("2.0.0", "1.5.0", kernel, None);
        let v2_json = serialize_manifest_json(&v2);
        assert!(matches!(
            parse_manifest_and_check("1.0.0", v2_json.as_bytes(), &ASTRALIS_UPDATE_PUBKEY),
            Err(UpdateError::IncompatibleVersion { .. })
        ));

        // Tampered JSON field -> InvalidSignature
        let forged_json = json.replace("1.1.0", "9.9.9");
        assert_eq!(
            parse_manifest_and_check("1.0.0", forged_json.as_bytes(), &ASTRALIS_UPDATE_PUBKEY)
                .unwrap_err(),
            UpdateError::Bundle(BundleError::InvalidSignature)
        );
    }

    #[test]
    fn tampered_payload_or_signature_never_touches_disk_slots() {
        let mut cfg = base_installed_config();
        let mut storage = MemoryBootSlotStorage::new(&cfg);
        let kernel = b"\x7fELF-kernel-v1.1.0-clean";
        let initrd = b"INITRD-v1.1.0";
        let manifest = make_signed_release("1.1.0", "1.0.0", kernel, Some(initrd));

        // 1. Corrupt 1 byte in kernel payload
        let mut bad_kernel = kernel.to_vec();
        bad_kernel[4] ^= 0xff;
        let err = apply_verified_update(
            &mut storage,
            &mut cfg,
            &bad_kernel,
            Some(initrd),
            &manifest,
            &ASTRALIS_UPDATE_PUBKEY,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            UpdateError::Bundle(BundleError::ChecksumMismatch { .. })
        ));
        assert_eq!(storage.slot_write_count, 0);
        assert_eq!(storage.boot_cfg_write_count, 0);
        assert_eq!(storage.bios_update_count, 0);
        assert_eq!(cfg.pending_slot, None);

        // 2. Corrupt 1 byte in initrd payload
        let mut bad_initrd = initrd.to_vec();
        bad_initrd[0] ^= 0x01;
        let err = apply_verified_update(
            &mut storage,
            &mut cfg,
            kernel,
            Some(&bad_initrd),
            &manifest,
            &ASTRALIS_UPDATE_PUBKEY,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            UpdateError::Bundle(BundleError::ChecksumMismatch { .. })
        ));
        assert_eq!(storage.slot_write_count, 0);
        assert_eq!(storage.boot_cfg_write_count, 0);

        // 3. Wrong public key
        let mut wrong_pk = ASTRALIS_UPDATE_PUBKEY;
        wrong_pk[0] ^= 0x01;
        let err = apply_verified_update(
            &mut storage,
            &mut cfg,
            kernel,
            Some(initrd),
            &manifest,
            &wrong_pk,
        )
        .unwrap_err();
        assert_eq!(err, UpdateError::Bundle(BundleError::InvalidSignature));
        assert_eq!(storage.slot_write_count, 0);
        assert_eq!(storage.boot_cfg_write_count, 0);
    }

    #[test]
    fn full_ab_update_lifecycle_apply_v1_1_0_then_confirm_slot_b() {
        let mut cfg = base_installed_config();
        let mut storage = MemoryBootSlotStorage::new(&cfg);
        let mut mgr = UpdateManager::new();

        let kernel_v110 = b"\x7fELF-astralis-kernel-1.1.0";
        let initrd_v110 = b"INITRD-astralis-1.1.0";
        let manifest = make_signed_release("1.1.0", "1.0.0", kernel_v110, Some(initrd_v110));
        let manifest_json = serialize_manifest_json(&manifest);

        // 1. Check manifest
        let available = mgr
            .check_manifest("1.0.0", manifest_json.as_bytes())
            .expect("check_manifest should succeed")
            .expect("v1.1.0 should be available");
        assert_eq!(available.version, "1.1.0");
        assert!(matches!(mgr.status(), UpdateStatus::Available(_)));

        // 2. Apply verified update -> writes inactive Slot B, stages pending_slot=Some(B), attempts=2
        let status = mgr
            .apply_update(
                &mut storage,
                &mut cfg,
                kernel_v110,
                Some(initrd_v110),
                &available,
            )
            .expect("verified update should stage cleanly");
        assert_eq!(
            status,
            UpdateStatus::ReadyToReboot {
                target_slot: SLOT_B,
                new_version: String::from("1.1.0"),
            }
        );
        assert_eq!(mgr.status(), &status);
        assert_eq!(cfg.active_slot, SLOT_A);
        assert_eq!(cfg.pending_slot, Some(SLOT_B));
        assert_eq!(cfg.boot_attempts, 2);
        assert_eq!(cfg.slot_a_version, "1.0.0");
        assert_eq!(cfg.slot_b_version, "1.1.0");
        assert_eq!(storage.slot_kernel(SLOT_B), Some(&kernel_v110[..]));
        assert_eq!(storage.slot_initrd(SLOT_B), Some(&initrd_v110[..]));
        assert!(storage.slot_kernel(SLOT_A).is_none()); // Active Slot A completely untouched!

        // Verify Legacy BIOS ASTB header was patched in lockstep
        assert_eq!(storage.bios_stage_sector[0x0011], SLOT_A);
        assert_eq!(storage.bios_stage_sector[0x0012], SLOT_B);
        assert_eq!(storage.bios_stage_sector[0x0013], 2);
        let bios_slot_b_klen = u32::from_le_bytes(
            storage.bios_stage_sector[0x0034..0x0038].try_into().unwrap(),
        );
        assert_eq!(bios_slot_b_klen as usize, kernel_v110.len());

        // 3. Reboot: bootloader picks pending Slot B and decrements boot_attempts to 1
        let (mut booted_cfg, decision) =
            simulate_boot_with_storage(&mut storage).expect("simulated boot should succeed");
        assert_eq!(decision.selected_slot, SLOT_B);
        assert!(!decision.fallback_triggered);
        assert_eq!(decision.remaining_attempts, 1);
        assert_eq!(decision.version, "1.1.0");

        // 4. Desktop boots cleanly -> confirm_successful_boot promotes Slot B to active_slot
        let promoted = confirm_successful_boot(&mut storage, &mut booted_cfg)
            .expect("confirm_successful_boot should succeed");
        assert!(promoted);
        assert_eq!(booted_cfg.active_slot, SLOT_B);
        assert_eq!(booted_cfg.pending_slot, None);
        assert_eq!(booted_cfg.boot_attempts, 0);

        // Verify persisted BOOT.CFG and BIOS header reflect confirmed Slot B
        let persisted = BootSlotConfig::parse(&storage.read_boot_cfg().unwrap()).unwrap();
        assert_eq!(persisted, booted_cfg);
        assert_eq!(storage.bios_stage_sector[0x0011], SLOT_B);
        assert_eq!(storage.bios_stage_sector[0x0012], BIOS_PENDING_SLOT_NONE);
        assert_eq!(storage.bios_stage_sector[0x0013], 0);

        // Calling confirm again is an idempotent no-op
        assert!(!confirm_successful_boot(&mut storage, &mut booted_cfg).unwrap());
    }

    #[test]
    fn failed_boot_automatic_rollback_lifecycle_bad_v1_2_0_to_slot_a() {
        let mut cfg = base_installed_config();
        let mut storage = MemoryBootSlotStorage::new(&cfg);
        let mut mgr = UpdateManager::new();

        // Build a real signed .aupd package for a buggy v1.2.0 kernel that crashes before desktop confirm
        let buggy_kernel = b"\x7fELF-buggy-kernel-1.2.0-panics-on-boot";
        let manifest = make_signed_release("1.2.0", "1.0.0", buggy_kernel, None);
        let aupd_bytes =
            AupdPackage::build_signed(&ASTRALIS_DEV_SIGNING_SEED, &manifest, buggy_kernel, None);

        let status = mgr
            .apply_aupd(&mut storage, &mut cfg, &aupd_bytes)
            .expect("valid signed .aupd should stage to Slot B");
        assert_eq!(
            status,
            UpdateStatus::ReadyToReboot {
                target_slot: SLOT_B,
                new_version: String::from("1.2.0"),
            }
        );
        assert_eq!(cfg.active_slot, SLOT_A);
        assert_eq!(cfg.pending_slot, Some(SLOT_B));
        assert_eq!(cfg.boot_attempts, 2);

        // Boot attempt #1: selects Slot B (remaining=1), crashes before confirm!
        let (cfg_after_1, boot1) = simulate_boot_with_storage(&mut storage).unwrap();
        assert_eq!(boot1.selected_slot, SLOT_B);
        assert!(!boot1.fallback_triggered);
        assert_eq!(boot1.remaining_attempts, 1);
        assert_eq!(boot1.version, "1.2.0");
        assert_eq!(cfg_after_1.pending_slot, Some(SLOT_B));

        // Boot attempt #2: selects Slot B (remaining=0), crashes again before confirm!
        let (cfg_after_2, boot2) = simulate_boot_with_storage(&mut storage).unwrap();
        assert_eq!(boot2.selected_slot, SLOT_B);
        assert!(!boot2.fallback_triggered);
        assert_eq!(boot2.remaining_attempts, 0);
        assert_eq!(boot2.version, "1.2.0");
        assert_eq!(cfg_after_2.pending_slot, Some(SLOT_B));

        // Boot attempt #3: boot_attempts == 0 -> AUTOMATIC ROLLBACK to healthy Slot A (v1.0.0)!
        let (cfg_after_3, boot3) = simulate_boot_with_storage(&mut storage).unwrap();
        assert_eq!(boot3.selected_slot, SLOT_A);
        assert!(boot3.fallback_triggered);
        assert_eq!(boot3.remaining_attempts, 0);
        assert_eq!(boot3.version, "1.0.0");
        assert_eq!(cfg_after_3.active_slot, SLOT_A);
        assert_eq!(cfg_after_3.pending_slot, None);
        assert_eq!(cfg_after_3.boot_attempts, 0);

        // Subsequent normal boot stays cleanly on Slot A with fallback_triggered=false
        let (_, boot4) = simulate_boot_with_storage(&mut storage).unwrap();
        assert_eq!(boot4.selected_slot, SLOT_A);
        assert!(!boot4.fallback_triggered);
        assert_eq!(boot4.version, "1.0.0");

        // Verify BIOS header also reflects rollback to Slot A
        assert_eq!(storage.bios_stage_sector[0x0011], SLOT_A);
        assert_eq!(storage.bios_stage_sector[0x0012], BIOS_PENDING_SLOT_NONE);
        assert_eq!(storage.bios_stage_sector[0x0013], 0);
    }

    #[test]
    fn alternating_ab_updates_slot_a_to_b_then_b_to_a() {
        let mut cfg = base_installed_config();
        let mut storage = MemoryBootSlotStorage::new(&cfg);

        // Update 1: Slot A (1.0.0) -> Slot B (1.1.0)
        let k110 = b"\x7fELF-v1.1.0";
        let m110 = make_signed_release("1.1.0", "1.0.0", k110, None);
        let st1 = apply_verified_update(
            &mut storage,
            &mut cfg,
            k110,
            None,
            &m110,
            &ASTRALIS_UPDATE_PUBKEY,
        )
        .unwrap();
        assert_eq!(
            st1,
            UpdateStatus::ReadyToReboot {
                target_slot: SLOT_B,
                new_version: String::from("1.1.0"),
            }
        );
        let (mut cfg, d1) = simulate_boot_with_storage(&mut storage).unwrap();
        assert_eq!(d1.selected_slot, SLOT_B);
        assert!(confirm_boot_for_slot(&mut storage, &mut cfg, SLOT_B).unwrap());
        assert_eq!(cfg.active_slot, SLOT_B);

        // Update 2: Slot B (1.1.0) -> Slot A (1.2.0)
        let k120 = b"\x7fELF-v1.2.0";
        let m120 = make_signed_release("1.2.0", "1.1.0", k120, None);
        let st2 = apply_verified_update(
            &mut storage,
            &mut cfg,
            k120,
            None,
            &m120,
            &ASTRALIS_UPDATE_PUBKEY,
        )
        .unwrap();
        assert_eq!(
            st2,
            UpdateStatus::ReadyToReboot {
                target_slot: SLOT_A,
                new_version: String::from("1.2.0"),
            }
        );
        assert_eq!(storage.slot_kernel(SLOT_A), Some(&k120[..]));
        assert_eq!(storage.slot_kernel(SLOT_B), Some(&k110[..]));
        let (mut cfg, d2) = simulate_boot_with_storage(&mut storage).unwrap();
        assert_eq!(d2.selected_slot, SLOT_A);
        assert_eq!(d2.version, "1.2.0");
        assert!(confirm_boot_for_slot(&mut storage, &mut cfg, SLOT_A).unwrap());
        assert_eq!(cfg.active_slot, SLOT_A);
        assert_eq!(cfg.slot_a_version, "1.2.0");
        assert_eq!(cfg.slot_b_version, "1.1.0");
    }

    #[test]
    fn storage_io_failure_leaves_boot_cfg_unchanged_and_sets_failed_status() {
        struct FailingWriteStorage;
        impl BootSlotStorage for FailingWriteStorage {
            fn read_boot_cfg(&mut self) -> Result<String, UpdateError> {
                Err(UpdateError::StorageIo(String::from("read error")))
            }
            fn write_boot_cfg_atomic(&mut self, _contents: &str) -> Result<(), UpdateError> {
                Err(UpdateError::StorageIo(String::from("disk full")))
            }
            fn write_slot_file(
                &mut self,
                _slot: u8,
                _kind: SlotPayloadKind,
                _data: &[u8],
            ) -> Result<Option<SlotWriteLocation>, UpdateError> {
                Ok(None)
            }
        }

        let mut cfg = base_installed_config();
        let before = cfg.clone();
        let mut storage = FailingWriteStorage;
        let mut mgr = UpdateManager::new();
        let kernel = b"\x7fELF-v1.1.0";
        let manifest = make_signed_release("1.1.0", "1.0.0", kernel, None);

        let err = mgr
            .apply_update(&mut storage, &mut cfg, kernel, None, &manifest)
            .unwrap_err();
        assert!(matches!(err, UpdateError::StorageIo(_)));
        assert_eq!(cfg, before);
        assert!(matches!(mgr.status(), UpdateStatus::Failed(_)));
    }

    #[test]
    fn invalid_bios_header_is_rejected() {
        let mut bad_sector = vec![0u8; 512];
        let update = BiosSlotUpdate {
            active_slot: SLOT_A,
            pending_slot: Some(SLOT_B),
            boot_attempts: 2,
            updated_slot: None,
            kernel_location: None,
            initrd_location: None,
            clear_initrd: false,
        };
        assert_eq!(
            patch_bios_boot_header(&mut bad_sector, &update).unwrap_err(),
            UpdateError::InvalidBiosHeader
        );
    }
}
