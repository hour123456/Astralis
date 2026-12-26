//! Native storage drivers (SATA 1/2/3 AHCI + SATAPI CD-ROM, NVMe PCIe, Legacy IDE/ATA/ATAPI),
//! IEEE 802.3 CRC32 + GPT/MBR dual-boot partition engine, and unified [`StorageManager`].
//!
//! Zero external dependencies; `#![cfg_attr(not(test), no_std)]` compatible for both bare-metal
//! `x86_64-unknown-none` and Linux host unit tests.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod ahci;
mod hw;
pub mod ide;
pub mod nvme;
pub mod partition;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub use astralis_abi::{BlockDevice, HalError, StorageBus, StorageDeviceInfo};
use drivers_platform::pci::PciDevice;
use kernel_arch as _;
use kernel_mm as _;

pub use hw::{
    decode_ata_string, decode_padded_ascii, parse_ata_identify_bytes, parse_ata_identify_words,
    AtaIdentifyData, SECTOR_SIZE_2048, SECTOR_SIZE_512,
};
pub use partition::{
    crc32, crc32_update, format_disk_gpt_dual_boot, parse_partitions, patch_mbr_ambr_header,
    try_parse_partitions, verify_gpt_consistency, BlockError, BorrowedBlockDevice,
    BoxedBlockDevice, DualBootLayout, GptHeader, Guid, ParsedPartitionTable, PartitionBlockDevice,
    PartitionEntry, PartitionKind, PartitionScheme, ASTRALIS_ROOT_GUID, BIOS_BOOT_GUID,
    EFI_SYSTEM_GUID, LINUX_FILESYSTEM_GUID, MICROSOFT_BASIC_DATA_GUID,
};

// ============================================================================
// MemBlockDevice (In-Memory RAM Disk & Test Block Device)
// ============================================================================

/// In-memory [`BlockDevice`] backed by a heap `Vec<u8>`.
///
/// Supports arbitrary sector sizes (512B HDD/SSD, 2048B ISO/CD-ROM, 4096B 4Kn), read-only mode,
/// flush counters, and full bounds/alignment enforcement — ideal for ramdisks and host tests.
#[derive(Debug, Clone)]
pub struct MemBlockDevice {
    data: Vec<u8>,
    sector_size: usize,
    info: StorageDeviceInfo,
    flush_count: u64,
}

impl MemBlockDevice {
    /// Creates a zero-initialized in-memory block device of `sector_count` sectors of `sector_size` bytes.
    ///
    /// # Panics
    /// Panics if `sector_size == 0` or `sector_count * sector_size` overflows `usize`.
    pub fn new(sector_count: u64, sector_size: usize) -> Self {
        assert!(sector_size > 0, "sector_size must be non-zero");
        let total_bytes = (sector_count as usize)
            .checked_mul(sector_size)
            .expect("MemBlockDevice byte size overflow");
        Self {
            data: vec![0u8; total_bytes],
            sector_size,
            info: StorageDeviceInfo {
                id: 0,
                name: String::from("ram0"),
                model: String::from("Astralis RAM Disk"),
                serial: String::from("ASTRALIS-RAM0"),
                bus: StorageBus::RamDisk,
                sector_size: sector_size as u32,
                total_sectors: sector_count,
                read_only: false,
                removable: false,
                is_ssd: true,
                link_speed: String::from("RAM"),
            },
            flush_count: 0,
        }
    }

    /// Creates a zero-initialized 512-byte sector RAM disk.
    pub fn new_512(sector_count: u64) -> Self {
        Self::new(sector_count, SECTOR_SIZE_512)
    }

    /// Creates a zero-initialized 2048-byte sector optical/ISO RAM disk (read-only by default).
    pub fn new_2048(sector_count: u64) -> Self {
        let mut dev = Self::new(sector_count, SECTOR_SIZE_2048);
        dev.info.bus = StorageBus::Satapi;
        dev.info.read_only = true;
        dev.info.removable = true;
        dev.info.is_ssd = false;
        dev.info.model = String::from("Astralis Virtual ISO");
        dev
    }

    /// Wraps an existing byte image whose length is a multiple of `sector_size`.
    pub fn from_bytes(bytes: Vec<u8>, sector_size: usize) -> Result<Self, BlockError> {
        if sector_size == 0 || bytes.len() % sector_size != 0 {
            return Err(HalError::InvalidParam);
        }
        let sector_count = (bytes.len() / sector_size) as u64;
        Ok(Self {
            data: bytes,
            sector_size,
            info: StorageDeviceInfo {
                id: 0,
                name: String::from("ram0"),
                model: String::from("Astralis Memory Image"),
                serial: String::from("ASTRALIS-IMG0"),
                bus: StorageBus::RamDisk,
                sector_size: sector_size as u32,
                total_sectors: sector_count,
                read_only: false,
                removable: false,
                is_ssd: true,
                link_speed: String::from("RAM"),
            },
            flush_count: 0,
        })
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.info.name = name.into();
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.info.model = model.into();
        self
    }

    pub fn with_bus(mut self, bus: StorageBus) -> Self {
        self.info.bus = bus;
        self
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.info.read_only = read_only;
        self
    }

    pub fn set_identity(&mut self, id: u32, name: String) {
        self.info.id = id;
        self.info.name = name;
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub const fn flush_count(&self) -> u64 {
        self.flush_count
    }

    fn byte_range(&self, lba: u64, byte_len: usize) -> Result<(usize, usize), BlockError> {
        if byte_len % self.sector_size != 0 {
            return Err(HalError::InvalidParam);
        }
        let req_sectors = (byte_len / self.sector_size) as u64;
        let end_lba = lba.checked_add(req_sectors).ok_or(HalError::OutOfBounds)?;
        if end_lba > self.info.total_sectors {
            return Err(HalError::OutOfBounds);
        }
        let start = (lba as usize)
            .checked_mul(self.sector_size)
            .ok_or(HalError::OutOfBounds)?;
        let end = start.checked_add(byte_len).ok_or(HalError::OutOfBounds)?;
        Ok((start, end))
    }
}

impl BlockDevice for MemBlockDevice {
    fn info(&self) -> StorageDeviceInfo {
        self.info.clone()
    }

    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn sector_count(&self) -> u64 {
        self.info.total_sectors
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        if buf.is_empty() {
            return Ok(());
        }
        let (start, end) = self.byte_range(lba, buf.len())?;
        buf.copy_from_slice(&self.data[start..end]);
        Ok(())
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        if self.info.read_only {
            return Err(HalError::ReadOnly);
        }
        if buf.is_empty() {
            return Ok(());
        }
        let (start, end) = self.byte_range(lba, buf.len())?;
        self.data[start..end].copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), HalError> {
        self.flush_count = self.flush_count.saturating_add(1);
        Ok(())
    }

    fn is_read_only(&self) -> bool {
        self.info.read_only
    }
}

// ============================================================================
// Unified StorageDevice & StorageManager
// ============================================================================

/// Polymorphic storage device managed by [`StorageManager`].
pub enum StorageDevice {
    Ahci(ahci::AhciDevice),
    Nvme(nvme::NvmeDevice),
    Ide(ide::IdeDevice),
    RamDisk(MemBlockDevice),
    Custom(Box<dyn BlockDevice>),
}

impl BlockDevice for StorageDevice {
    fn info(&self) -> StorageDeviceInfo {
        match self {
            Self::Ahci(d) => d.info(),
            Self::Nvme(d) => d.info(),
            Self::Ide(d) => d.info(),
            Self::RamDisk(d) => d.info(),
            Self::Custom(d) => d.info(),
        }
    }

    fn sector_size(&self) -> usize {
        match self {
            Self::Ahci(d) => d.sector_size(),
            Self::Nvme(d) => d.sector_size(),
            Self::Ide(d) => d.sector_size(),
            Self::RamDisk(d) => d.sector_size(),
            Self::Custom(d) => d.sector_size(),
        }
    }

    fn sector_count(&self) -> u64 {
        match self {
            Self::Ahci(d) => d.sector_count(),
            Self::Nvme(d) => d.sector_count(),
            Self::Ide(d) => d.sector_count(),
            Self::RamDisk(d) => d.sector_count(),
            Self::Custom(d) => d.sector_count(),
        }
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        match self {
            Self::Ahci(d) => d.read_sectors(lba, buf),
            Self::Nvme(d) => d.read_sectors(lba, buf),
            Self::Ide(d) => d.read_sectors(lba, buf),
            Self::RamDisk(d) => d.read_sectors(lba, buf),
            Self::Custom(d) => d.read_sectors(lba, buf),
        }
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        match self {
            Self::Ahci(d) => d.write_sectors(lba, buf),
            Self::Nvme(d) => d.write_sectors(lba, buf),
            Self::Ide(d) => d.write_sectors(lba, buf),
            Self::RamDisk(d) => d.write_sectors(lba, buf),
            Self::Custom(d) => d.write_sectors(lba, buf),
        }
    }

    fn flush(&mut self) -> Result<(), HalError> {
        match self {
            Self::Ahci(d) => d.flush(),
            Self::Nvme(d) => d.flush(),
            Self::Ide(d) => d.flush(),
            Self::RamDisk(d) => d.flush(),
            Self::Custom(d) => d.flush(),
        }
    }

    fn is_read_only(&self) -> bool {
        match self {
            Self::Ahci(d) => d.is_read_only(),
            Self::Nvme(d) => d.is_read_only(),
            Self::Ide(d) => d.is_read_only(),
            Self::RamDisk(d) => d.is_read_only(),
            Self::Custom(d) => d.is_read_only(),
        }
    }
}

/// Unified storage subsystem manager coordinating NVMe, SATA AHCI/SATAPI, Legacy IDE/ATAPI,
/// and RAM disks across the kernel, VFS, Installer, and Device Manager.
pub struct StorageManager {
    devices: Vec<StorageDevice>,
    ahci_controllers: Vec<ahci::AhciControllerInfo>,
    next_id: u32,
}

impl StorageManager {
    /// Creates an empty `StorageManager`.
    pub const fn new() -> Self {
        Self {
            devices: Vec::new(),
            ahci_controllers: Vec::new(),
            next_id: 0,
        }
    }

    /// Probes all PCI NVMe (`01:08:02`), SATA AHCI (`01:06:01`), and Legacy IDE/ATAPI (`01:01` +
    /// `0x1F0`/`0x170`) storage devices and assigns canonical names (`nvme0n1`, `sda`, `sr0`, `hda`).
    ///
    /// # Safety
    /// Must be called after physical frame allocator (`kernel-mm`) and PCI enumeration are ready.
    pub unsafe fn discover_all(pci_devices: &[PciDevice], hhdm_offset: u64) -> Self {
        let mut mgr = Self::new();
        let mut nvme_idx = 0u32;
        let mut sata_disk_idx = 0u8;
        let mut optical_idx = 0u32;
        let mut ide_disk_idx = 0u8;

        // 1. NVMe PCIe controllers (`01:08:02`)
        for pci_dev in pci_devices {
            if nvme::is_nvme_controller(pci_dev) {
                if let Ok(mut dev) = nvme::probe_pci_controller(pci_dev, hhdm_offset) {
                    let id = mgr.alloc_id();
                    let name = format!("nvme{}n{}", nvme_idx, dev.nsid());
                    dev.set_identity(id, name);
                    nvme_idx += 1;
                    mgr.devices.push(StorageDevice::Nvme(dev));
                }
            }
        }

        // 2. SATA AHCI controllers (`01:06:01`) -> SATA disks & SATAPI CD-ROMs
        for pci_dev in pci_devices {
            if ahci::is_ahci_controller(pci_dev) {
                if let Ok((ctrl_info, devs)) = ahci::probe_pci_controller(pci_dev, hhdm_offset) {
                    mgr.ahci_controllers.push(ctrl_info);
                    for mut dev in devs {
                        let id = mgr.alloc_id();
                        let name = match dev.port_type() {
                            ahci::SataPortType::Satapi => {
                                let n = format!("sr{}", optical_idx);
                                optical_idx += 1;
                                n
                            }
                            _ => {
                                let letter = (b'a' + sata_disk_idx.min(25)) as char;
                                sata_disk_idx = sata_disk_idx.saturating_add(1);
                                format!("sd{}", letter)
                            }
                        };
                        dev.set_identity(id, name);
                        mgr.devices.push(StorageDevice::Ahci(dev));
                    }
                }
            }
        }

        // 3. Legacy IDE/ATA & ATAPI PIO fallback (`01:01` + `0x1F0`/`0x170`)
        let ide_devs = ide::discover_ide_devices(pci_devices);
        for mut dev in ide_devs {
            let id = mgr.alloc_id();
            let name = match dev.kind() {
                ide::IdeDriveKind::Atapi => {
                    let n = format!("sr{}", optical_idx);
                    optical_idx += 1;
                    n
                }
                _ => {
                    let letter = (b'a' + ide_disk_idx.min(25)) as char;
                    ide_disk_idx = ide_disk_idx.saturating_add(1);
                    format!("hd{}", letter)
                }
            };
            dev.set_identity(id, name);
            mgr.devices.push(StorageDevice::Ide(dev));
        }

        mgr
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Registers a [`StorageDevice`] and returns its assigned manager device ID.
    pub fn add_device(&mut self, mut dev: StorageDevice) -> u32 {
        let id = self.alloc_id();
        match &mut dev {
            StorageDevice::Ahci(d) => {
                let name = d.info().name;
                d.set_identity(id, name);
            }
            StorageDevice::Nvme(d) => {
                let name = d.info().name;
                d.set_identity(id, name);
            }
            StorageDevice::Ide(d) => {
                let name = d.info().name;
                d.set_identity(id, name);
            }
            StorageDevice::RamDisk(d) => {
                let name = d.info().name;
                d.set_identity(id, name);
            }
            StorageDevice::Custom(_) => {}
        }
        self.devices.push(dev);
        id
    }

    /// Convenience helper registering an in-memory [`MemBlockDevice`].
    pub fn add_ramdisk(&mut self, disk: MemBlockDevice) -> u32 {
        self.add_device(StorageDevice::RamDisk(disk))
    }

    /// Returns metadata for every discovered/registered storage device.
    pub fn list_devices(&self) -> Vec<StorageDeviceInfo> {
        self.devices.iter().map(|d| d.info()).collect()
    }

    /// Returns metadata for all discovered AHCI HBA controllers.
    pub fn ahci_controllers(&self) -> &[ahci::AhciControllerInfo] {
        &self.ahci_controllers
    }

    /// Returns writable, non-optical block devices suitable as installation targets.
    pub fn installable_disks(&self) -> Vec<StorageDeviceInfo> {
        self.devices
            .iter()
            .map(|d| d.info())
            .filter(|info| {
                !info.read_only
                    && !matches!(info.bus, StorageBus::Satapi | StorageBus::Atapi)
                    && info.total_sectors > 0
            })
            .collect()
    }

    /// Returns optical drives (SATAPI / ATAPI CD-ROMs) suitable for mounting `/cdrom`.
    pub fn optical_drives(&self) -> Vec<StorageDeviceInfo> {
        self.devices
            .iter()
            .map(|d| d.info())
            .filter(|info| matches!(info.bus, StorageBus::Satapi | StorageBus::Atapi))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.devices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&StorageDevice> {
        self.devices.get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut StorageDevice> {
        self.devices.get_mut(index)
    }

    pub fn find_by_id_mut(&mut self, id: u32) -> Option<&mut StorageDevice> {
        self.devices.iter_mut().find(|d| d.info().id == id)
    }

    pub fn find_by_name_mut(&mut self, name: &str) -> Option<&mut StorageDevice> {
        self.devices.iter_mut().find(|d| d.info().name == name)
    }

    /// Parses GPT or MBR partitions on device `index`.
    pub fn partitions_for(&mut self, index: usize) -> Vec<PartitionEntry> {
        match self.devices.get_mut(index) {
            Some(dev) => parse_partitions(dev),
            None => Vec::new(),
        }
    }
}

impl Default for StorageManager {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Comprehensive Host Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    /// Encodes an ASCII string into ATA IDENTIFY big-endian-per-word format (padded with spaces).
    fn encode_ata_string(text: &str, word_count: usize) -> Vec<u16> {
        let mut bytes = vec![b' '; word_count * 2];
        let src = text.as_bytes();
        let copy_len = src.len().min(bytes.len());
        bytes[..copy_len].copy_from_slice(&src[..copy_len]);
        let mut words = Vec::with_capacity(word_count);
        for chunk in bytes.chunks_exact(2) {
            words.push(((chunk[0] as u16) << 8) | (chunk[1] as u16));
        }
        words
    }

    // ------------------------------------------------------------------------
    // 1. CRC32 & UEFI Mixed-Endian GUID Tests
    // ------------------------------------------------------------------------

    #[test]
    fn crc32_ieee_802_3_standard_vectors_and_incremental() {
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

        let part1 = crc32_update(0, b"1234");
        let combined = crc32_update(part1, b"56789");
        assert_eq!(combined, 0xCBF4_3926);
    }

    #[test]
    fn guid_mixed_endian_encoding_and_parse_roundtrip() {
        // BIOS Boot Partition GUID bytes spell "Hah!IdontNeedEFI" in mixed-endian on-disk layout!
        assert_eq!(BIOS_BOOT_GUID.0, *b"Hah!IdontNeedEFI");
        assert_eq!(
            format!("{BIOS_BOOT_GUID}"),
            "21686148-6449-6E6F-744E-656564454649"
        );
        assert_eq!(
            Guid::parse("21686148-6449-6E6F-744E-656564454649"),
            Some(BIOS_BOOT_GUID)
        );

        assert_eq!(
            format!("{EFI_SYSTEM_GUID}"),
            "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
        );
        assert_eq!(
            Guid::parse("c12a7328-f81f-11d2-ba4b-00a0c93ec93b"),
            Some(EFI_SYSTEM_GUID)
        );

        let root_str = format!("{ASTRALIS_ROOT_GUID}");
        assert_eq!(Guid::parse(&root_str), Some(ASTRALIS_ROOT_GUID));
        assert!(Guid::ZERO.is_zero());
        assert!(!BIOS_BOOT_GUID.is_zero());
        assert_eq!(Guid::parse("not-a-guid"), None);
    }

    // ------------------------------------------------------------------------
    // 2. GPT Dual-Boot Formatter, CRC32, Round-Trip & Backup Consistency
    // ------------------------------------------------------------------------

    #[test]
    fn gpt_dual_boot_full_disk_preserves_ambr_and_roundtrips() {
        // 128 MiB virtual disk (262,144 × 512B sectors -> >= 96 MiB, so full 64 MiB ESP!).
        let total_sectors = 128 * 2048u64;
        let mut disk = MemBlockDevice::new_512(total_sectors);

        // Synthetic 512-byte `mbr.bin` containing bootstrap code + `AMBR` header at 0x1A8.
        let mut fake_mbr_bin = [0u8; 512];
        fake_mbr_bin[0..4].copy_from_slice(&[0xFA, 0x31, 0xC0, 0x8E]);
        fake_mbr_bin[0x1A8..0x1AC].copy_from_slice(b"AMBR");
        fake_mbr_bin[0x1AC..0x1B4].copy_from_slice(&34u64.to_le_bytes()); // stage2_lba = 34
        fake_mbr_bin[0x1B4..0x1B6].copy_from_slice(&64u16.to_le_bytes()); // stage2_sectors = 64
        // Poison bytes inside 0x1BE..0x200 to prove formatter overwrites partition table cleanly!
        fake_mbr_bin[0x1BE..0x200].fill(0xCC);

        let layout = format_disk_gpt_dual_boot(&mut disk, Some(&fake_mbr_bin))
            .expect("128 MiB GPT dual-boot format should succeed");

        // Verify flush was called!
        assert_eq!(disk.flush_count(), 1);

        // Verify Protective MBR at LBA 0 preserved 440B boot code + AMBR header, wrote 0xEE + 0x55AA!
        let mut lba0 = [0u8; 512];
        disk.read_sectors(0, &mut lba0).unwrap();
        assert_eq!(&lba0[0..4], &[0xFA, 0x31, 0xC0, 0x8E]);
        assert_eq!(&lba0[0x1A8..0x1AC], b"AMBR");
        assert_eq!(
            u64::from_le_bytes(lba0[0x1AC..0x1B4].try_into().unwrap()),
            34
        );
        assert_eq!(
            u16::from_le_bytes(lba0[0x1B4..0x1B6].try_into().unwrap()),
            64
        );
        assert_eq!(lba0[0x1BE + 4], 0xEE); // Protective GPT MBR type
        assert_eq!(
            u32::from_le_bytes(lba0[0x1BE + 8..0x1BE + 12].try_into().unwrap()),
            1
        );
        assert_eq!(
            u32::from_le_bytes(lba0[0x1BE + 12..0x1BE + 16].try_into().unwrap()),
            (total_sectors - 1) as u32
        );
        assert_eq!(&lba0[0x1FE..0x200], &[0x55, 0xAA]);

        // Verify layout geometry:
        // Partition 1: BIOS Boot (LBA 34..=2047)
        assert_eq!(layout.bios_boot.start_lba, 34);
        assert_eq!(layout.bios_boot.end_lba, 2047);
        assert_eq!(layout.bios_boot.sector_count, 2014);
        assert_eq!(layout.bios_boot.type_guid, BIOS_BOOT_GUID);
        // Partition 2: ESP (64 MiB = 131,072 sectors starting at LBA 2048)
        assert_eq!(layout.esp.start_lba, 2048);
        assert_eq!(layout.esp.sector_count, 64 * 2048);
        assert_eq!(layout.esp.type_guid, EFI_SYSTEM_GUID);
        // Partition 3: AstralisFS Root (remaining space up to last_usable_lba = total_sectors - 34)
        assert_eq!(layout.root.start_lba, layout.esp.end_lba + 1);
        assert_eq!(layout.root.end_lba, total_sectors - 34);
        assert_eq!(layout.root.type_guid, ASTRALIS_ROOT_GUID);

        // Verify Primary & Backup GPT headers + arrays match & pass strict IEEE CRC32 checks!
        let (primary_hdr, backup_hdr) =
            verify_gpt_consistency(&mut disk).expect("primary and backup GPT must be consistent");
        assert_eq!(primary_hdr.my_lba, 1);
        assert_eq!(primary_hdr.alternate_lba, total_sectors - 1);
        assert_eq!(backup_hdr.my_lba, total_sectors - 1);
        assert_eq!(backup_hdr.alternate_lba, 1);
        assert_eq!(primary_hdr.disk_guid, layout.disk_guid);
        assert_eq!(
            primary_hdr.partition_entry_array_crc32,
            backup_hdr.partition_entry_array_crc32
        );

        // Round-trip `parse_partitions`!
        let parsed = parse_partitions(&mut disk);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].kind, PartitionKind::BiosBoot);
        assert_eq!(parsed[0].type_guid, BIOS_BOOT_GUID);
        assert_eq!(parsed[0].start_lba, 34);
        assert_eq!(parsed[0].end_lba, 2047);
        assert_eq!(parsed[0].name, "BIOS Boot");

        assert_eq!(parsed[1].kind, PartitionKind::EfiSystem);
        assert_eq!(parsed[1].type_guid, EFI_SYSTEM_GUID);
        assert_eq!(parsed[1].start_lba, 2048);
        assert_eq!(parsed[1].sector_count, 64 * 2048);
        assert_eq!(parsed[1].name, "Astralis ESP");

        assert_eq!(parsed[2].kind, PartitionKind::AstralisRoot);
        assert_eq!(parsed[2].type_guid, ASTRALIS_ROOT_GUID);
        assert_eq!(parsed[2].start_lba, layout.root.start_lba);
        assert_eq!(parsed[2].end_lba, layout.root.end_lba);
        assert_eq!(parsed[2].name, "Astralis Root");
    }

    #[test]
    fn gpt_dual_boot_scales_esp_cleanly_on_small_test_disks() {
        // 48 MiB test disk (< 96 MiB) -> 16 MiB ESP!
        let mut disk_48m = MemBlockDevice::new_512(48 * 2048);
        let layout_48m = format_disk_gpt_dual_boot(&mut disk_48m, None).unwrap();
        assert_eq!(layout_48m.esp.start_lba, 2048);
        assert_eq!(layout_48m.esp.sector_count, 16 * 2048);
        assert!(layout_48m.root.sector_count > 30 * 2048);
        verify_gpt_consistency(&mut disk_48m).unwrap();

        // 16 MiB test disk (< 32 MiB) -> 4 MiB ESP!
        let mut disk_16m = MemBlockDevice::new_512(16 * 2048);
        let layout_16m = format_disk_gpt_dual_boot(&mut disk_16m, None).unwrap();
        assert_eq!(layout_16m.esp.sector_count, 4 * 2048);
        assert!(layout_16m.root.sector_count > 10 * 2048);
        verify_gpt_consistency(&mut disk_16m).unwrap();

        // Read-only disk must be rejected with HalError::ReadOnly!
        let mut ro_disk = MemBlockDevice::new_512(48 * 2048).with_read_only(true);
        assert_eq!(
            format_disk_gpt_dual_boot(&mut ro_disk, None),
            Err(HalError::ReadOnly)
        );
    }

    #[test]
    fn gpt_recovers_automatically_from_backup_when_primary_corrupted() {
        let mut disk = MemBlockDevice::new_512(48 * 2048);
        let layout = format_disk_gpt_dual_boot(&mut disk, None).unwrap();

        // Corrupt a single byte in the Primary GPT Header (LBA 1) so its CRC32 fails!
        let mut bad_lba1 = [0u8; 512];
        disk.read_sectors(1, &mut bad_lba1).unwrap();
        bad_lba1[60] ^= 0xFF;
        disk.write_sectors(1, &bad_lba1).unwrap();

        // Consistency check MUST detect the mismatch...
        assert!(verify_gpt_consistency(&mut disk).is_err());

        // ...while `try_parse_partitions` automatically recovers from the valid Backup GPT!
        let recovered = try_parse_partitions(&mut disk).unwrap();
        assert_eq!(recovered.scheme, PartitionScheme::Gpt);
        assert!(recovered.recovered_from_backup);
        assert_eq!(recovered.entries.len(), 3);
        assert_eq!(recovered.entries[1].start_lba, layout.esp.start_lba);
        assert_eq!(recovered.entries[2].end_lba, layout.root.end_lba);
    }

    #[test]
    fn mbr_partition_table_parsing() {
        let mut disk = MemBlockDevice::new_512(65536);
        let mut mbr = [0u8; 512];
        // Entry 1: Bootable FAT32 LBA (0x0C) at LBA 2048, size 16384
        let e1 = 0x1BE;
        mbr[e1] = 0x80;
        mbr[e1 + 4] = 0x0C;
        mbr[e1 + 8..e1 + 12].copy_from_slice(&2048u32.to_le_bytes());
        mbr[e1 + 12..e1 + 16].copy_from_slice(&16384u32.to_le_bytes());
        // Entry 2: Linux (0x83) at LBA 18432, size 40000
        let e2 = 0x1BE + 16;
        mbr[e2] = 0x00;
        mbr[e2 + 4] = 0x83;
        mbr[e2 + 8..e2 + 12].copy_from_slice(&18432u32.to_le_bytes());
        mbr[e2 + 12..e2 + 16].copy_from_slice(&40000u32.to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xAA;

        disk.write_sectors(0, &mbr).unwrap();
        let tbl = try_parse_partitions(&mut disk).unwrap();
        assert_eq!(tbl.scheme, PartitionScheme::Mbr);
        assert_eq!(tbl.entries.len(), 2);

        assert!(tbl.entries[0].bootable);
        assert_eq!(tbl.entries[0].kind, PartitionKind::Fat32);
        assert_eq!(tbl.entries[0].mbr_type, 0x0C);
        assert_eq!(tbl.entries[0].start_lba, 2048);
        assert_eq!(tbl.entries[0].sector_count, 16384);

        assert!(!tbl.entries[1].bootable);
        assert_eq!(tbl.entries[1].kind, PartitionKind::LinuxFilesystem);
        assert_eq!(tbl.entries[1].start_lba, 18432);
        assert_eq!(tbl.entries[1].end_lba, 18432 + 40000 - 1);
    }

    // ------------------------------------------------------------------------
    // 3. PartitionBlockDevice Strict Bounds & Isolation Tests
    // ------------------------------------------------------------------------

    #[test]
    fn partition_block_device_bounds_isolation_and_translation() {
        let mut disk = MemBlockDevice::new_512(4096);
        // Write sentinel bytes right before (LBA 99) and right after (LBA 110) partition [100..110).
        let sentinel_before = [0xAAu8; 512];
        let sentinel_after = [0xBBu8; 512];
        disk.write_sectors(99, &sentinel_before).unwrap();
        disk.write_sectors(110, &sentinel_after).unwrap();

        // Out-of-bounds construction must fail.
        assert!(PartitionBlockDevice::new(BorrowedBlockDevice(&mut disk), 4090, 10).is_err());
        assert!(PartitionBlockDevice::new(BorrowedBlockDevice(&mut disk), 100, 0).is_err());
        assert!(
            PartitionBlockDevice::new(BorrowedBlockDevice(&mut disk), u64::MAX - 2, 10).is_err()
        );

        {
            let mut part =
                PartitionBlockDevice::new(BorrowedBlockDevice(&mut disk), 100, 10).unwrap();
            assert_eq!(part.sector_count(), 10);
            assert_eq!(part.sector_size(), 512);

            // Write valid sectors 0 and 9 (first and last inside partition).
            let sec0 = [0x11u8; 512];
            let sec9 = [0x99u8; 512];
            part.write_sectors(0, &sec0).unwrap();
            part.write_sectors(9, &sec9).unwrap();

            let mut read_back = [0u8; 512];
            part.read_sectors(0, &mut read_back).unwrap();
            assert_eq!(read_back, sec0);
            part.read_sectors(9, &mut read_back).unwrap();
            assert_eq!(read_back, sec9);

            // Out-of-bounds read/write at end, spanning boundary, or overflowing u64 MUST fail!
            let mut two_secs = [0u8; 1024];
            assert_eq!(part.read_sectors(10, &mut read_back), Err(HalError::OutOfBounds));
            assert_eq!(part.read_sectors(9, &mut two_secs), Err(HalError::OutOfBounds));
            assert_eq!(part.write_sectors(10, &sec0), Err(HalError::OutOfBounds));
            assert_eq!(part.write_sectors(9, &two_secs), Err(HalError::OutOfBounds));
            assert_eq!(
                part.read_sectors(u64::MAX, &mut read_back),
                Err(HalError::OutOfBounds)
            );

            // Misaligned buffer length must return InvalidParam.
            let mut bad_buf = [0u8; 300];
            assert_eq!(part.read_sectors(0, &mut bad_buf), Err(HalError::InvalidParam));
            assert_eq!(part.write_sectors(0, &bad_buf), Err(HalError::InvalidParam));

            // Read-only partition wrapper rejects writes.
            let mut ro_part = part.with_read_only(true);
            assert_eq!(ro_part.write_sectors(0, &sec0), Err(HalError::ReadOnly));
        }

        // Verify physical disk LBAs 99, 100, 109, 110 — sentinels untouched, writes translated!
        let mut check = [0u8; 512];
        disk.read_sectors(99, &mut check).unwrap();
        assert_eq!(check, sentinel_before);
        disk.read_sectors(100, &mut check).unwrap();
        assert_eq!(check, [0x11u8; 512]);
        disk.read_sectors(109, &mut check).unwrap();
        assert_eq!(check, [0x99u8; 512]);
        disk.read_sectors(110, &mut check).unwrap();
        assert_eq!(check, sentinel_after);
    }

    // ------------------------------------------------------------------------
    // 4. ATA IDENTIFY Decoding Tests (SSD, HDD, 4Kn, ATAPI)
    // ------------------------------------------------------------------------

    #[test]
    fn ata_identify_string_decoding_ssd_lba48_and_atapi() {
        let mut words = [0u16; 256];
        // Serial (words 10..20), Firmware (23..27), Model (27..47)
        words[10..20].copy_from_slice(&encode_ata_string("S4EVNX0R123456A", 10));
        words[23..27].copy_from_slice(&encode_ata_string("SVT02B6Q", 4));
        words[27..47].copy_from_slice(&encode_ata_string("Samsung SSD 870 EVO 1TB", 20));
        // LBA48 supported (word 83 bit 10) + 1,953,525,168 sectors (~1 TB)
        words[83] = 1 << 10;
        let lba48: u64 = 1_953_525_168;
        words[100] = (lba48 & 0xFFFF) as u16;
        words[101] = ((lba48 >> 16) & 0xFFFF) as u16;
        words[102] = ((lba48 >> 32) & 0xFFFF) as u16;
        words[103] = ((lba48 >> 48) & 0xFFFF) as u16;
        // SATA Gen3 capability (word 76 bit 3) + Solid-State Drive (word 217 == 1)
        words[76] = (1 << 1) | (1 << 2) | (1 << 3);
        words[217] = 1;

        // Also test via raw 512-byte little-endian DMA byte buffer!
        let mut raw_bytes = [0u8; 512];
        for (i, &w) in words.iter().enumerate() {
            let le = w.to_le_bytes();
            raw_bytes[i * 2] = le[0];
            raw_bytes[i * 2 + 1] = le[1];
        }

        let id = parse_ata_identify_bytes(&raw_bytes);
        assert_eq!(id.model, "Samsung SSD 870 EVO 1TB");
        assert_eq!(id.serial, "S4EVNX0R123456A");
        assert_eq!(id.firmware, "SVT02B6Q");
        assert!(!id.is_atapi);
        assert!(id.supports_lba48);
        assert_eq!(id.total_sectors, 1_953_525_168);
        assert_eq!(id.logical_sector_size, 512);
        assert!(id.is_ssd);
        assert_eq!(id.max_sata_gen, 3);

        // Spinning 7200 RPM HDD with 4096-byte logical sectors (4Kn)
        let mut hdd_words = words;
        hdd_words[217] = 7200;
        hdd_words[106] = 0x4000 | (1 << 12); // valid + logical sector > 512B
        hdd_words[117] = 2048; // 2048 words = 4096 bytes
        hdd_words[118] = 0;
        let hdd = parse_ata_identify_words(&hdd_words);
        assert!(!hdd.is_ssd);
        assert_eq!(hdd.nominal_rpm, 7200);
        assert_eq!(hdd.logical_sector_size, 4096);

        // ATAPI CD-ROM identify
        let mut cd_words = [0u16; 256];
        cd_words[0] = (1 << 15) | (5 << 8) | (1 << 7); // ATAPI CD-ROM, removable
        cd_words[27..47].copy_from_slice(&encode_ata_string("QEMU DVD-ROM", 20));
        let cd = parse_ata_identify_words(&cd_words);
        assert!(cd.is_atapi);
        assert!(cd.removable);
        assert!(!cd.is_ssd);
        assert_eq!(cd.model, "QEMU DVD-ROM");
        assert_eq!(cd.logical_sector_size, 2048);
    }

    // ------------------------------------------------------------------------
    // 5. AHCI, NVMe & IDE Struct Layouts, Alignments & Protocol Decoders
    // ------------------------------------------------------------------------

    #[test]
    fn ahci_and_nvme_struct_sizes_alignments_and_decoders() {
        // AHCI DMA structures (exact AHCI 1.3.1 binary contract)
        assert_eq!(size_of::<ahci::HbaCmdHeader>(), 32);
        assert_eq!(align_of::<ahci::HbaCmdHeader>(), 4);
        assert_eq!(size_of::<ahci::HbaPrdtEntry>(), 16);
        assert_eq!(size_of::<ahci::HbaCmdTable>(), 256);
        assert_eq!(offset_of!(ahci::HbaCmdTable, acmd), 0x40);
        assert_eq!(offset_of!(ahci::HbaCmdTable, prdt), 0x80);
        assert_eq!(size_of::<ahci::FisRegH2D>(), 20);
        assert_eq!(size_of::<ahci::HbaReceivedFis>(), 256);

        // AHCI SSTS Gen1/Gen2/Gen3 link speed & signature classification
        let gen1 = ahci::decode_ssts(0x113); // IPM=1, SPD=1, DET=3
        assert!(gen1.is_active());
        assert_eq!(gen1.sata_gen, 1);
        assert!(gen1.link_speed_str().contains("1.5 Gbps"));

        let gen2 = ahci::decode_ssts(0x123);
        assert!(gen2.is_active());
        assert_eq!(gen2.sata_gen, 2);
        assert!(gen2.link_speed_str().contains("3.0 Gbps"));

        let gen3 = ahci::decode_ssts(0x133);
        assert!(gen3.is_active());
        assert_eq!(gen3.sata_gen, 3);
        assert!(gen3.link_speed_str().contains("6.0 Gbps"));

        assert!(!ahci::decode_ssts(0x000).is_active());
        assert_eq!(
            ahci::classify_port_signature(ahci::SATA_SIG_ATA),
            ahci::SataPortType::Sata
        );
        assert_eq!(
            ahci::classify_port_signature(ahci::SATA_SIG_ATAPI),
            ahci::SataPortType::Satapi
        );
        assert_eq!(
            ahci::classify_port_signature(0xFFFF_FFFF),
            ahci::SataPortType::None
        );

        // SCSI READ(10) CDB & READ CAPACITY(10) decoding
        let cdb = ahci::build_scsi_read10_cdb(0x0001_0203, 16);
        assert_eq!(cdb[0], 0x28);
        assert_eq!(&cdb[2..6], &[0x00, 0x01, 0x02, 0x03]);
        assert_eq!(&cdb[7..9], &[0x00, 0x10]);

        // Capacity: last_lba = 32767 -> 32768 sectors × 2048B = 64 MiB ISO
        let cap_resp = [0x00, 0x00, 0x7F, 0xFF, 0x00, 0x00, 0x08, 0x00];
        assert_eq!(ahci::parse_scsi_read_capacity10(&cap_resp), (32768, 2048));

        // NVMe DMA structures (exact NVMe 1.4/2.0 binary contract)
        assert_eq!(size_of::<nvme::NvmeSubmissionEntry>(), 64);
        assert_eq!(align_of::<nvme::NvmeSubmissionEntry>(), 8);
        assert_eq!(size_of::<nvme::NvmeCompletionEntry>(), 16);
        assert_eq!(align_of::<nvme::NvmeCompletionEntry>(), 4);

        // NVMe CAP decoding & doorbell stride math
        // MQES=1023 (1024 entries), CQR=1, TO=20 (10s), DSTRD=0 (4B stride), MPSMIN=0 (4KiB)
        let cap_raw: u64 = 1023u64 | (1u64 << 16) | (20u64 << 24) | (0u64 << 32) | (0u64 << 48);
        let cap = nvme::NvmeCap::decode(cap_raw);
        assert_eq!(cap.max_queue_entries(), 1024);
        assert!(cap.contiguous_queues_required);
        assert_eq!(cap.doorbell_stride(), 4);
        assert_eq!(cap.sq_doorbell_offset(0), 0x1000);
        assert_eq!(cap.cq_doorbell_offset(0), 0x1004);
        assert_eq!(cap.sq_doorbell_offset(1), 0x1008);
        assert_eq!(cap.cq_doorbell_offset(1), 0x100C);
        assert_eq!(cap.min_page_size(), 4096);

        // NVMe CC enable encoding (`MPS=0, IOSQES=6, IOCQES=4, EN=1`)
        let cc = nvme::build_cc_enable();
        assert_eq!(cc & 1, 1); // EN
        assert_eq!((cc >> 7) & 0xF, 0); // MPS = 0 (4 KiB)
        assert_eq!((cc >> 16) & 0xF, 6); // IOSQES = 6 (64B)
        assert_eq!((cc >> 20) & 0xF, 4); // IOCQES = 4 (16B)

        // NVMe Identify Controller & Namespace parsing
        let mut ctrl_buf = [0u8; 4096];
        ctrl_buf[0..2].copy_from_slice(&0x144Du16.to_le_bytes()); // Samsung
        ctrl_buf[4..24].copy_from_slice(b"S64GNS0R998877X     ");
        ctrl_buf[24..64].copy_from_slice(b"Samsung SSD 980 PRO 1TB                 ");
        ctrl_buf[64..72].copy_from_slice(b"5B2QGXA7");
        ctrl_buf[77] = 5; // MDTS = 2^5 * 4 KiB = 128 KiB
        ctrl_buf[516..520].copy_from_slice(&1u32.to_le_bytes());
        let ctrl = nvme::NvmeIdentifyController::parse(&ctrl_buf);
        assert_eq!(ctrl.serial, "S64GNS0R998877X");
        assert_eq!(ctrl.model, "Samsung SSD 980 PRO 1TB");
        assert_eq!(ctrl.firmware, "5B2QGXA7");
        assert_eq!(ctrl.num_namespaces, 1);
        assert_eq!(ctrl.max_transfer_bytes(4096, 65536), 65536);

        let mut ns_buf = [0u8; 4096];
        ns_buf[0..8].copy_from_slice(&2_000_409_264u64.to_le_bytes());
        ns_buf[8..16].copy_from_slice(&2_000_409_264u64.to_le_bytes());
        ns_buf[26] = 1; // FLBAS index 1
        // LBAF[1]: LBADS = 12 (2^12 = 4096 bytes)
        ns_buf[128 + 4..128 + 8].copy_from_slice(&(12u32 << 16).to_le_bytes());
        let ns = nvme::NvmeIdentifyNamespace::parse(&ns_buf);
        assert_eq!(ns.nsze, 2_000_409_264);
        assert_eq!(ns.sector_size, 4096);

        // NVMe PRP contiguous builder: 1 page, 2 pages, and 4 pages (PRP List)
        let mut prp_list = [0u64; 16];
        assert_eq!(
            nvme::prepare_prp_contiguous(0x10_0000, 4096, 0x20_0000, &mut prp_list),
            Ok((0x10_0000, 0))
        );
        assert_eq!(
            nvme::prepare_prp_contiguous(0x10_0000, 8192, 0x20_0000, &mut prp_list),
            Ok((0x10_0000, 0x10_1000))
        );
        assert_eq!(
            nvme::prepare_prp_contiguous(0x10_0000, 16384, 0x20_0000, &mut prp_list),
            Ok((0x10_0000, 0x20_0000))
        );
        assert_eq!(prp_list[0], 0x10_1000);
        assert_eq!(prp_list[1], 0x10_2000);
        assert_eq!(prp_list[2], 0x10_3000);

        // IDE signature classification & LBA28/LBA48 boundary crossing detection
        assert_eq!(ide::classify_ide_signature(0x00, 0x00), ide::IdeDriveKind::Ata);
        assert_eq!(ide::classify_ide_signature(0x14, 0xEB), ide::IdeDriveKind::Atapi);
        assert_eq!(ide::classify_ide_signature(0x3C, 0xC3), ide::IdeDriveKind::SataBridge);
        assert_eq!(ide::classify_ide_signature(0xFF, 0xFF), ide::IdeDriveKind::None);
        assert!(!ide::requires_lba48(ide::ATA_LBA28_MAX, 1));
        assert!(ide::requires_lba48(ide::ATA_LBA28_MAX, 2)); // crosses ATA_LBA28_MAX + 1!
        assert!(ide::requires_lba48(ide::ATA_LBA28_MAX - 3, 5)); // multi-sector boundary crossing
        assert!(!ide::requires_lba48(0, 255));
        assert!(ide::requires_lba48(0, 256));
    }

    // ------------------------------------------------------------------------
    // 6. StorageManager & MemBlockDevice Integration Test
    // ------------------------------------------------------------------------

    #[test]
    fn storage_manager_unifies_disks_optical_and_partitions() {
        let mut mgr = StorageManager::new();

        let mut ssd = MemBlockDevice::new_512(48 * 2048)
            .with_name("sda")
            .with_bus(StorageBus::AhciSata);
        format_disk_gpt_dual_boot(&mut ssd, None).unwrap();

        let cdrom = MemBlockDevice::new_2048(1024).with_name("sr0");

        let id0 = mgr.add_ramdisk(ssd);
        let id1 = mgr.add_ramdisk(cdrom);
        assert_eq!(id0, 0);
        assert_eq!(id1, 1);

        let all = mgr.list_devices();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "sda");
        assert_eq!(all[1].name, "sr0");

        assert_eq!(mgr.installable_disks().len(), 1);
        assert_eq!(mgr.installable_disks()[0].name, "sda");

        assert_eq!(mgr.optical_drives().len(), 1);
        assert_eq!(mgr.optical_drives()[0].name, "sr0");
        assert_eq!(mgr.optical_drives()[0].sector_size, 2048);

        let parts = mgr.partitions_for(0);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].kind, PartitionKind::BiosBoot);
        assert_eq!(parts[1].kind, PartitionKind::EfiSystem);
        assert_eq!(parts[2].kind, PartitionKind::AstralisRoot);

        // Optical drive must refuse writes via StorageDevice trait delegation.
        let sr = mgr.find_by_name_mut("sr0").unwrap();
        assert!(sr.is_read_only());
        assert_eq!(sr.write_sectors(0, &[0u8; 2048]), Err(HalError::ReadOnly));
    }

    #[test]
    fn dual_boot_partition_slices_and_ambr_patching_preserve_gpt_integrity() {
        let mut raw_mbr = [0u8; 512];
        raw_mbr[0x1A8..0x1AC].copy_from_slice(b"AMBR");
        assert!(patch_mbr_ambr_header(&mut raw_mbr, 34, 64));
        assert_eq!(
            u64::from_le_bytes(raw_mbr[0x1AC..0x1B4].try_into().unwrap()),
            34
        );
        assert_eq!(
            u16::from_le_bytes(raw_mbr[0x1B4..0x1B6].try_into().unwrap()),
            64
        );

        let mut non_ambr = [0u8; 512];
        assert!(!patch_mbr_ambr_header(&mut non_ambr, 34, 64));

        // Format a 48 MiB disk, then write payloads into all 3 partitions via PartitionBlockDevice::from_entry.
        let mut disk = MemBlockDevice::new_512(48 * 2048);
        let layout = format_disk_gpt_dual_boot(&mut disk, Some(&raw_mbr)).unwrap();

        // Write simulated `bios_stage.bin` into Partition 1 (BIOS Boot)
        {
            let mut bios_part =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &layout.bios_boot)
                    .unwrap();
            let mut stage2 = [0u8; 512];
            stage2[8..12].copy_from_slice(b"ASTB");
            bios_part.write_sectors(0, &stage2).unwrap();
        }
        // Write simulated FAT32 boot sector into Partition 2 (ESP)
        {
            let mut esp_part =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &layout.esp)
                    .unwrap();
            let mut bpb = [0u8; 512];
            bpb[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
            bpb[510..512].copy_from_slice(&[0x55, 0xAA]);
            esp_part.write_sectors(0, &bpb).unwrap();
        }
        // Write simulated AstralisFS superblock into Partition 3 (Root)
        {
            let mut root_part =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &layout.root)
                    .unwrap();
            let mut sb = [0u8; 512];
            sb[0..8].copy_from_slice(b"ASTRFS01");
            root_part.write_sectors(0, &sb).unwrap();
            // Also write the very last sector of Root right before Backup GPT!
            let last_rel = root_part.sector_count() - 1;
            root_part.write_sectors(last_rel, &[0x5Au8; 512]).unwrap();
            // One sector past Root MUST be rejected so Backup GPT can NEVER be clobbered!
            assert_eq!(
                root_part.write_sectors(root_part.sector_count(), &[0xFFu8; 512]),
                Err(HalError::OutOfBounds)
            );
        }

        // Verify Primary & Backup GPT remain 100% intact and CRC-valid after all partition writes!
        verify_gpt_consistency(&mut disk).expect("GPT metadata must remain intact");

        // Verify raw physical LBAs match expected payloads.
        let mut sec = [0u8; 512];
        disk.read_sectors(34, &mut sec).unwrap();
        assert_eq!(&sec[8..12], b"ASTB");
        disk.read_sectors(2048, &mut sec).unwrap();
        assert_eq!(&sec[0..3], &[0xEB, 0x58, 0x90]);
        disk.read_sectors(layout.root.start_lba, &mut sec).unwrap();
        assert_eq!(&sec[0..8], b"ASTRFS01");

        // Verify MemBlockDevice::from_bytes + BoxedBlockDevice wrapper
        let img = disk.as_bytes().to_vec();
        let boxed = BoxedBlockDevice(Box::new(MemBlockDevice::from_bytes(img, 512).unwrap()));
        let mut esp_boxed = PartitionBlockDevice::from_entry(boxed, &layout.esp).unwrap();
        esp_boxed.read_sectors(0, &mut sec).unwrap();
        assert_eq!(&sec[510..512], &[0x55, 0xAA]);
    }
}
