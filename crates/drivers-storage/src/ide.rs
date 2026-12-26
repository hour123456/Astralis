//! Legacy IDE/ATA & ATAPI (`PCI 01:01`) PIO Fallback Driver.
//!
//! Supports Primary (`0x1F0`/`0x3F6`) and Secondary (`0x170`/`0x376`) channels (Master/Slave),
//! as well as PCI Native-IDE BAR0..BAR3 channels, providing:
//! - Floating-bus (`0xFF`) fast skip so non-IDE systems never hang.
//! - ATA `IDENTIFY (0xEC)` + LBA28/LBA48 `READ SECTORS` / `WRITE SECTORS` / `FLUSH CACHE`.
//! - ATAPI `IDENTIFY PACKET DEVICE (0xA1)` + `PACKET (0xA0)` with SCSI `READ CAPACITY(10)`
//!   and `READ(10)` for 2048-byte optical CD-ROM/ISO sectors.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use astralis_abi::{BlockDevice, HalError, StorageBus, StorageDeviceInfo};
use drivers_platform::pci::{PciBarKind, PciDevice};

use crate::ahci::{
    build_scsi_read10_cdb, build_scsi_read_capacity10_cdb, parse_scsi_read_capacity10,
    SCSI_CMD_TEST_UNIT_READY,
};
use crate::hw::{inb, inw, outb, outw, parse_ata_identify_words, SECTOR_SIZE_2048, SECTOR_SIZE_512};

// ============================================================================
// IDE / ATA / ATAPI Constants
// ============================================================================

/// PCI Class/Subclass for Legacy & Native IDE Controllers (`01:01`).
pub const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
pub const PCI_SUBCLASS_IDE: u8 = 0x01;

/// Standard legacy ISA IDE I/O & control base ports.
pub const PRIMARY_IO_BASE: u16 = 0x1F0;
pub const PRIMARY_CTRL_BASE: u16 = 0x3F6;
pub const SECONDARY_IO_BASE: u16 = 0x170;
pub const SECONDARY_CTRL_BASE: u16 = 0x376;

/// Register offsets from `io_base`.
pub const ATA_REG_DATA: u16 = 0;
pub const ATA_REG_ERROR_FEATURES: u16 = 1;
pub const ATA_REG_SECCOUNT: u16 = 2;
pub const ATA_REG_LBA_LO: u16 = 3;
pub const ATA_REG_LBA_MID: u16 = 4;
pub const ATA_REG_LBA_HI: u16 = 5;
pub const ATA_REG_HDDEVSEL: u16 = 6;
pub const ATA_REG_STATUS_CMD: u16 = 7;

/// ATA Status Register bit masks.
pub const ATA_SR_ERR: u8 = 0x01;
pub const ATA_SR_DRQ: u8 = 0x08;
pub const ATA_SR_DF: u8 = 0x20;
pub const ATA_SR_DRDY: u8 = 0x40;
pub const ATA_SR_BSY: u8 = 0x80;

/// Device Control Register (`ctrl_base + 0`) bit masks.
pub const ATA_CTRL_NIEN: u8 = 0x02;

/// ATA PIO Command Opcodes.
pub const ATA_CMD_READ_PIO: u8 = 0x20;
pub const ATA_CMD_READ_PIO_EXT: u8 = 0x24;
pub const ATA_CMD_WRITE_PIO: u8 = 0x30;
pub const ATA_CMD_WRITE_PIO_EXT: u8 = 0x34;
pub const ATA_CMD_PACKET: u8 = 0xA0;
pub const ATA_CMD_IDENTIFY_PACKET: u8 = 0xA1;
pub const ATA_CMD_FLUSH_CACHE: u8 = 0xE7;
pub const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;
pub const ATA_CMD_IDENTIFY: u8 = 0xEC;

/// Maximum LBA addressable by 28-bit ATA PIO (`2^28 - 1`).
pub const ATA_LBA28_MAX: u64 = 0x0FFF_FFFF;

/// Bounded polling limit for PIO status registers so broken drives never hang.
const IDE_POLL_LIMIT: usize = 500_000;

/// I/O port pair for a single IDE channel (Primary or Secondary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdeChannelPorts {
    pub io_base: u16,
    pub ctrl_base: u16,
}

impl IdeChannelPorts {
    pub const PRIMARY: Self = Self {
        io_base: PRIMARY_IO_BASE,
        ctrl_base: PRIMARY_CTRL_BASE,
    };
    pub const SECONDARY: Self = Self {
        io_base: SECONDARY_IO_BASE,
        ctrl_base: SECONDARY_CTRL_BASE,
    };
}

/// Drive selection on an IDE channel (Master = 0, Slave = 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdeDriveSelect {
    Master = 0,
    Slave = 1,
}

impl IdeDriveSelect {
    #[inline]
    pub const fn bit(self) -> u8 {
        match self {
            Self::Master => 0,
            Self::Slave => 1,
        }
    }
}

/// Protocol classification of a probed IDE device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdeDriveKind {
    None,
    Ata,
    Atapi,
    SataBridge,
}

/// Classifies an IDE device signature from `(LBA_MID, LBA_HI)` register values after `IDENTIFY`.
pub const fn classify_ide_signature(lba_mid: u8, lba_hi: u8) -> IdeDriveKind {
    match (lba_mid, lba_hi) {
        (0x00, 0x00) => IdeDriveKind::Ata,
        (0x14, 0xEB) | (0x69, 0x96) => IdeDriveKind::Atapi,
        (0x3C, 0xC3) => IdeDriveKind::SataBridge,
        _ => IdeDriveKind::None,
    }
}

/// Returns `true` if a transfer of `sector_count` sectors starting at `lba` exceeds LBA28 limits
/// (either crossing `ATA_LBA28_MAX + 1` or transferring more than 255 sectors) and therefore requires LBA48.
pub const fn requires_lba48(lba: u64, sector_count: usize) -> bool {
    lba.saturating_add(sector_count as u64) > ATA_LBA28_MAX + 1 || sector_count > 255
}

/// Returns `true` if `dev` is a PCI IDE controller (`Class 01, Subclass 01`).
pub const fn is_ide_controller(dev: &PciDevice) -> bool {
    dev.class_code == PCI_CLASS_MASS_STORAGE && dev.subclass == PCI_SUBCLASS_IDE
}

/// Extracts Primary and Secondary IDE channel I/O bases from a PCI IDE device, falling back
/// cleanly to legacy ISA ports (`0x1F0/0x3F6`, `0x170/0x376`) when in compatibility mode.
pub fn ide_channels_from_pci(dev: &PciDevice) -> [IdeChannelPorts; 2] {
    let primary_native = (dev.prog_if & 0x01) != 0;
    let secondary_native = (dev.prog_if & 0x04) != 0;

    let primary = if primary_native {
        let io = dev
            .bar_address(0)
            .filter(|b| b.kind == PciBarKind::Io && b.address > 0 && b.address <= u16::MAX as u64)
            .map(|b| b.address as u16)
            .unwrap_or(PRIMARY_IO_BASE);
        let ctrl = dev
            .bar_address(1)
            .filter(|b| b.kind == PciBarKind::Io && b.address > 0 && b.address <= u16::MAX as u64)
            .map(|b| (b.address as u16).wrapping_add(2))
            .unwrap_or(PRIMARY_CTRL_BASE);
        IdeChannelPorts {
            io_base: io,
            ctrl_base: ctrl,
        }
    } else {
        IdeChannelPorts::PRIMARY
    };

    let secondary = if secondary_native {
        let io = dev
            .bar_address(2)
            .filter(|b| b.kind == PciBarKind::Io && b.address > 0 && b.address <= u16::MAX as u64)
            .map(|b| b.address as u16)
            .unwrap_or(SECONDARY_IO_BASE);
        let ctrl = dev
            .bar_address(3)
            .filter(|b| b.kind == PciBarKind::Io && b.address > 0 && b.address <= u16::MAX as u64)
            .map(|b| (b.address as u16).wrapping_add(2))
            .unwrap_or(SECONDARY_CTRL_BASE);
        IdeChannelPorts {
            io_base: io,
            ctrl_base: ctrl,
        }
    } else {
        IdeChannelPorts::SECONDARY
    };

    [primary, secondary]
}

// ============================================================================
// IDE / ATA / ATAPI BlockDevice Driver
// ============================================================================

/// Concrete PIO block device for an IDE ATA disk or ATAPI optical drive.
pub struct IdeDevice {
    ports: IdeChannelPorts,
    drive: IdeDriveSelect,
    kind: IdeDriveKind,
    supports_lba48: bool,
    sector_size: usize,
    total_sectors: u64,
    info: StorageDeviceInfo,
}

// Safety: `IdeDevice` owns its channel/drive state and serializes PIO via `&mut self`.
unsafe impl Send for IdeDevice {}

impl IdeDevice {
    /// Returns the IDE channel I/O ports for this device.
    pub const fn ports(&self) -> IdeChannelPorts {
        self.ports
    }

    /// Returns whether this device is Master or Slave on its channel.
    pub const fn drive_select(&self) -> IdeDriveSelect {
        self.drive
    }

    /// Returns whether this device is ATA or ATAPI.
    pub const fn kind(&self) -> IdeDriveKind {
        self.kind
    }

    /// Assigns manager-level device ID and canonical name (e.g. `hda`, `sr0`).
    pub fn set_identity(&mut self, id: u32, name: String) {
        self.info.id = id;
        self.info.name = name;
    }

    /// Standard 400 ns IDE bus settle delay via 4 reads of Alternate Status.
    #[inline]
    unsafe fn delay_400ns(&self) {
        for _ in 0..4 {
            let _ = inb(self.ports.ctrl_base);
        }
    }

    /// Bounded poll until `BSY == 0`.
    unsafe fn wait_not_busy(&self) -> Result<u8, HalError> {
        for _ in 0..IDE_POLL_LIMIT {
            let st = inb(self.ports.io_base + ATA_REG_STATUS_CMD);
            if st == 0xFF {
                return Err(HalError::NoDevice);
            }
            if (st & ATA_SR_BSY) == 0 {
                return Ok(st);
            }
            core::hint::spin_loop();
        }
        Err(HalError::Timeout)
    }

    /// Bounded poll until `BSY == 0 && DRQ == 1`, returning `IoError` on `ERR` or `DF`.
    unsafe fn wait_drq(&self) -> Result<(), HalError> {
        for _ in 0..IDE_POLL_LIMIT {
            let st = inb(self.ports.io_base + ATA_REG_STATUS_CMD);
            if st == 0xFF {
                return Err(HalError::NoDevice);
            }
            if (st & ATA_SR_BSY) == 0 {
                if (st & (ATA_SR_ERR | ATA_SR_DF)) != 0 {
                    return Err(HalError::IoError);
                }
                if (st & ATA_SR_DRQ) != 0 {
                    return Ok(());
                }
            }
            core::hint::spin_loop();
        }
        Err(HalError::Timeout)
    }

    /// Executes an ATA LBA28 or LBA48 PIO read or write for up to 255 sectors.
    fn ata_pio_transfer(
        &mut self,
        lba: u64,
        sector_count: usize,
        mut dst: Option<&mut [u8]>,
        src: Option<&[u8]>,
    ) -> Result<(), HalError> {
        let is_write = src.is_some();
        let needs_lba48 = requires_lba48(lba, sector_count);
        let use_lba48 = self.supports_lba48 && needs_lba48;
        if !use_lba48 && needs_lba48 {
            return Err(HalError::OutOfBounds);
        }

        let words_per_sector = self.sector_size / 2;
        let io = self.ports.io_base;

        unsafe {
            outb(self.ports.ctrl_base, ATA_CTRL_NIEN);
            self.wait_not_busy()?;

            if use_lba48 {
                outb(io + ATA_REG_HDDEVSEL, 0x40 | (self.drive.bit() << 4));
                self.delay_400ns();
                self.wait_not_busy()?;

                // High bytes first (LBA48 protocol).
                outb(io + ATA_REG_SECCOUNT, ((sector_count >> 8) & 0xFF) as u8);
                outb(io + ATA_REG_LBA_LO, ((lba >> 24) & 0xFF) as u8);
                outb(io + ATA_REG_LBA_MID, ((lba >> 32) & 0xFF) as u8);
                outb(io + ATA_REG_LBA_HI, ((lba >> 40) & 0xFF) as u8);

                // Low bytes second.
                outb(io + ATA_REG_SECCOUNT, (sector_count & 0xFF) as u8);
                outb(io + ATA_REG_LBA_LO, (lba & 0xFF) as u8);
                outb(io + ATA_REG_LBA_MID, ((lba >> 8) & 0xFF) as u8);
                outb(io + ATA_REG_LBA_HI, ((lba >> 16) & 0xFF) as u8);

                let cmd = if is_write {
                    ATA_CMD_WRITE_PIO_EXT
                } else {
                    ATA_CMD_READ_PIO_EXT
                };
                outb(io + ATA_REG_STATUS_CMD, cmd);
            } else {
                let head = 0xE0 | (self.drive.bit() << 4) | (((lba >> 24) & 0x0F) as u8);
                outb(io + ATA_REG_HDDEVSEL, head);
                self.delay_400ns();
                self.wait_not_busy()?;

                outb(io + ATA_REG_SECCOUNT, (sector_count & 0xFF) as u8);
                outb(io + ATA_REG_LBA_LO, (lba & 0xFF) as u8);
                outb(io + ATA_REG_LBA_MID, ((lba >> 8) & 0xFF) as u8);
                outb(io + ATA_REG_LBA_HI, ((lba >> 16) & 0xFF) as u8);

                let cmd = if is_write {
                    ATA_CMD_WRITE_PIO
                } else {
                    ATA_CMD_READ_PIO
                };
                outb(io + ATA_REG_STATUS_CMD, cmd);
            }

            for sec in 0..sector_count {
                self.delay_400ns();
                self.wait_drq()?;
                let base = sec * self.sector_size;

                if let Some(s) = src {
                    for w in 0..words_per_sector {
                        let off = base + w * 2;
                        let word = u16::from_le_bytes([s[off], s[off + 1]]);
                        outw(io + ATA_REG_DATA, word);
                    }
                } else if let Some(ref mut d) = dst {
                    for w in 0..words_per_sector {
                        let off = base + w * 2;
                        let word = inw(io + ATA_REG_DATA);
                        let bytes = word.to_le_bytes();
                        d[off] = bytes[0];
                        d[off + 1] = bytes[1];
                    }
                }
            }

            let st = self.wait_not_busy()?;
            if (st & (ATA_SR_ERR | ATA_SR_DF)) != 0 {
                return Err(HalError::IoError);
            }
            Ok(())
        }
    }

    /// Executes an ATAPI `PACKET (0xA0)` PIO command with a 12-byte SCSI CDB and optional read payload.
    fn atapi_packet_pio(&mut self, cdb: &[u8; 12], dst: &mut [u8]) -> Result<(), HalError> {
        let io = self.ports.io_base;
        let max_chunk = dst.len().min(0xFFFE) as u16;

        unsafe {
            outb(self.ports.ctrl_base, ATA_CTRL_NIEN);
            outb(io + ATA_REG_HDDEVSEL, 0xA0 | (self.drive.bit() << 4));
            self.delay_400ns();
            self.wait_not_busy()?;

            outb(io + ATA_REG_ERROR_FEATURES, 0x00); // PIO mode
            outb(io + ATA_REG_SECCOUNT, 0x00);
            outb(io + ATA_REG_LBA_LO, 0x00);
            outb(io + ATA_REG_LBA_MID, (max_chunk & 0xFF) as u8);
            outb(io + ATA_REG_LBA_HI, ((max_chunk >> 8) & 0xFF) as u8);
            outb(io + ATA_REG_STATUS_CMD, ATA_CMD_PACKET);

            self.delay_400ns();
            self.wait_drq()?;

            // Send 6 little-endian 16-bit words (12-byte SCSI CDB).
            for i in 0..6 {
                let w = u16::from_le_bytes([cdb[i * 2], cdb[i * 2 + 1]]);
                outw(io + ATA_REG_DATA, w);
            }

            let mut received = 0usize;
            while received < dst.len() {
                self.delay_400ns();
                let st = self.wait_not_busy()?;
                if (st & (ATA_SR_ERR | ATA_SR_DF)) != 0 {
                    return Err(HalError::IoError);
                }
                if (st & ATA_SR_DRQ) == 0 {
                    break;
                }

                let lo = inb(io + ATA_REG_LBA_MID) as usize;
                let hi = inb(io + ATA_REG_LBA_HI) as usize;
                let byte_count = (hi << 8) | lo;
                if byte_count == 0 {
                    break;
                }
                let words = (byte_count + 1) / 2;
                for _ in 0..words {
                    let w = inw(io + ATA_REG_DATA);
                    let bytes = w.to_le_bytes();
                    if received < dst.len() {
                        dst[received] = bytes[0];
                        received += 1;
                    }
                    if received < dst.len() {
                        dst[received] = bytes[1];
                        received += 1;
                    }
                }
            }

            let st = self.wait_not_busy()?;
            if (st & (ATA_SR_ERR | ATA_SR_DF)) != 0 {
                return Err(HalError::IoError);
            }
            if !dst.is_empty() && received < dst.len() {
                return Err(HalError::IoError);
            }
            Ok(())
        }
    }

    fn atapi_read_capacity(&mut self) -> Result<(u64, u32), HalError> {
        let tur = [SCSI_CMD_TEST_UNIT_READY; 12];
        let _ = self.atapi_packet_pio(&tur, &mut []);

        let cdb = build_scsi_read_capacity10_cdb();
        let mut resp = [0u8; 8];
        for _ in 0..2 {
            if self.atapi_packet_pio(&cdb, &mut resp).is_ok() {
                return Ok(parse_scsi_read_capacity10(&resp));
            }
        }
        Err(HalError::IoError)
    }
}

impl BlockDevice for IdeDevice {
    fn info(&self) -> StorageDeviceInfo {
        self.info.clone()
    }

    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn sector_count(&self) -> u64 {
        self.total_sectors
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        if buf.is_empty() {
            return Ok(());
        }
        let sec_sz = self.sector_size;
        if buf.len() % sec_sz != 0 {
            return Err(HalError::InvalidParam);
        }
        let req_sectors = (buf.len() / sec_sz) as u64;
        if self.total_sectors > 0 {
            let end = lba.checked_add(req_sectors).ok_or(HalError::OutOfBounds)?;
            if end > self.total_sectors {
                return Err(HalError::OutOfBounds);
            }
        }

        match self.kind {
            IdeDriveKind::Ata | IdeDriveKind::SataBridge => {
                let max_per_io = if self.supports_lba48 { 255 } else { 128 };
                let mut cur_lba = lba;
                let mut offset = 0usize;
                while offset < buf.len() {
                    let rem = (buf.len() - offset) / sec_sz;
                    let chunk = rem.min(max_per_io);
                    let chunk_bytes = chunk * sec_sz;
                    self.ata_pio_transfer(
                        cur_lba,
                        chunk,
                        Some(&mut buf[offset..offset + chunk_bytes]),
                        None,
                    )?;
                    offset += chunk_bytes;
                    cur_lba += chunk as u64;
                }
                Ok(())
            }
            IdeDriveKind::Atapi => {
                if lba > u32::MAX as u64 {
                    return Err(HalError::OutOfBounds);
                }
                // Read up to 16 × 2048B = 32 KiB per ATAPI PIO packet.
                let max_per_io = 16usize;
                let mut cur_lba = lba;
                let mut offset = 0usize;
                while offset < buf.len() {
                    let rem = (buf.len() - offset) / sec_sz;
                    let chunk = rem.min(max_per_io);
                    let chunk_bytes = chunk * sec_sz;
                    let cdb = build_scsi_read10_cdb(cur_lba as u32, chunk as u16);
                    self.atapi_packet_pio(&cdb, &mut buf[offset..offset + chunk_bytes])?;
                    offset += chunk_bytes;
                    cur_lba += chunk as u64;
                }
                Ok(())
            }
            IdeDriveKind::None => Err(HalError::NoDevice),
        }
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        if self.kind == IdeDriveKind::Atapi {
            return Err(HalError::ReadOnly);
        }
        if buf.is_empty() {
            return Ok(());
        }
        let sec_sz = self.sector_size;
        if buf.len() % sec_sz != 0 {
            return Err(HalError::InvalidParam);
        }
        let req_sectors = (buf.len() / sec_sz) as u64;
        let end = lba.checked_add(req_sectors).ok_or(HalError::OutOfBounds)?;
        if end > self.total_sectors {
            return Err(HalError::OutOfBounds);
        }

        let max_per_io = if self.supports_lba48 { 255 } else { 128 };
        let mut cur_lba = lba;
        let mut offset = 0usize;
        while offset < buf.len() {
            let rem = (buf.len() - offset) / sec_sz;
            let chunk = rem.min(max_per_io);
            let chunk_bytes = chunk * sec_sz;
            self.ata_pio_transfer(cur_lba, chunk, None, Some(&buf[offset..offset + chunk_bytes]))?;
            offset += chunk_bytes;
            cur_lba += chunk as u64;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), HalError> {
        if self.kind == IdeDriveKind::Atapi {
            return Ok(());
        }
        let io = self.ports.io_base;
        unsafe {
            outb(self.ports.ctrl_base, ATA_CTRL_NIEN);
            outb(io + ATA_REG_HDDEVSEL, 0xE0 | (self.drive.bit() << 4));
            self.delay_400ns();
            self.wait_not_busy()?;
            let cmd = if self.supports_lba48 {
                ATA_CMD_FLUSH_CACHE_EXT
            } else {
                ATA_CMD_FLUSH_CACHE
            };
            outb(io + ATA_REG_STATUS_CMD, cmd);
            let st = self.wait_not_busy()?;
            if (st & (ATA_SR_ERR | ATA_SR_DF)) != 0 {
                return Err(HalError::IoError);
            }
            Ok(())
        }
    }

    fn is_read_only(&self) -> bool {
        self.info.read_only
    }
}

// ============================================================================
// IDE Channel & Drive Probing
// ============================================================================

/// Probes a single `(channel, drive)` slot for an ATA disk or ATAPI optical drive.
///
/// # Safety
/// Must only be called when no competing driver owns `ports`.
pub unsafe fn probe_drive(
    ports: IdeChannelPorts,
    drive: IdeDriveSelect,
    channel_idx: usize,
) -> Option<IdeDevice> {
    let io = ports.io_base;
    let ctrl = ports.ctrl_base;

    // 1. Floating bus check: `0xFF` means no controller exists on this channel.
    if inb(io + ATA_REG_STATUS_CMD) == 0xFF {
        return None;
    }

    // 2. Disable IDE IRQs on this channel and select drive.
    outb(ctrl, ATA_CTRL_NIEN);
    outb(io + ATA_REG_HDDEVSEL, 0xA0 | (drive.bit() << 4));
    for _ in 0..4 {
        let _ = inb(ctrl);
    }

    // 3. Zero sector count & LBA registers and send `IDENTIFY (0xEC)`.
    outb(io + ATA_REG_SECCOUNT, 0);
    outb(io + ATA_REG_LBA_LO, 0);
    outb(io + ATA_REG_LBA_MID, 0);
    outb(io + ATA_REG_LBA_HI, 0);
    outb(io + ATA_REG_STATUS_CMD, ATA_CMD_IDENTIFY);

    let initial_status = inb(io + ATA_REG_STATUS_CMD);
    if initial_status == 0x00 || initial_status == 0xFF {
        return None;
    }

    // Wait boundedly for BSY to clear.
    let mut bsy_cleared = false;
    for _ in 0..IDE_POLL_LIMIT {
        let st = inb(io + ATA_REG_STATUS_CMD);
        if st == 0xFF {
            return None;
        }
        if (st & ATA_SR_BSY) == 0 {
            bsy_cleared = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !bsy_cleared {
        return None;
    }

    let lba_mid = inb(io + ATA_REG_LBA_MID);
    let lba_hi = inb(io + ATA_REG_LBA_HI);
    let kind = classify_ide_signature(lba_mid, lba_hi);
    if kind == IdeDriveKind::None {
        return None;
    }

    let is_atapi = kind == IdeDriveKind::Atapi;
    if is_atapi {
        // Re-issue `IDENTIFY PACKET DEVICE (0xA1)` for ATAPI drives.
        outb(io + ATA_REG_HDDEVSEL, 0xA0 | (drive.bit() << 4));
        for _ in 0..4 {
            let _ = inb(ctrl);
        }
        outb(io + ATA_REG_STATUS_CMD, ATA_CMD_IDENTIFY_PACKET);
        for _ in 0..4 {
            let _ = inb(ctrl);
        }
    }

    // Wait boundedly for DRQ or ERR.
    let mut drq_ready = false;
    for _ in 0..IDE_POLL_LIMIT {
        let st = inb(io + ATA_REG_STATUS_CMD);
        if st == 0xFF {
            return None;
        }
        if (st & ATA_SR_BSY) == 0 {
            if (st & (ATA_SR_ERR | ATA_SR_DF)) != 0 {
                return None;
            }
            if (st & ATA_SR_DRQ) != 0 {
                drq_ready = true;
                break;
            }
        }
        core::hint::spin_loop();
    }
    if !drq_ready {
        return None;
    }

    let mut words = [0u16; 256];
    for w in &mut words {
        *w = inw(io + ATA_REG_DATA);
    }

    let id = parse_ata_identify_words(&words);
    let slot_num = channel_idx * 2 + (drive.bit() as usize);

    let mut dev = IdeDevice {
        ports,
        drive,
        kind,
        supports_lba48: id.supports_lba48,
        sector_size: if is_atapi {
            SECTOR_SIZE_2048
        } else {
            (id.logical_sector_size as usize).max(SECTOR_SIZE_512)
        },
        total_sectors: id.total_sectors,
        info: StorageDeviceInfo::default(),
    };

    if is_atapi {
        if let Ok((sectors, sec_sz)) = dev.atapi_read_capacity() {
            dev.total_sectors = sectors;
            dev.sector_size = sec_sz as usize;
        }
    }

    dev.info = StorageDeviceInfo {
        id: 0,
        name: if is_atapi {
            format!("cdrom{}", slot_num)
        } else {
            let letter = (b'a' + (slot_num as u8).min(25)) as char;
            format!("hd{}", letter)
        },
        model: if id.model.is_empty() {
            String::from(if is_atapi {
                "ATAPI Optical Drive"
            } else {
                "IDE ATA Disk"
            })
        } else {
            id.model
        },
        serial: id.serial,
        bus: if is_atapi {
            StorageBus::Atapi
        } else {
            StorageBus::IdeAta
        },
        sector_size: dev.sector_size as u32,
        total_sectors: dev.total_sectors,
        read_only: is_atapi,
        removable: is_atapi || id.removable,
        is_ssd: id.is_ssd,
        link_speed: String::from(if is_atapi {
            "ATAPI PIO"
        } else {
            "ATA/IDE PIO"
        }),
    };

    Some(dev)
}

/// Discovers all Legacy IDE/ATA and ATAPI devices across standard ISA ports (`0x1F0`/`0x170`)
/// and any PCI IDE (`01:01`) controllers present in `pci_devices`.
///
/// # Safety
/// Performs raw x86 I/O port probing on bare-metal targets.
pub unsafe fn discover_ide_devices(pci_devices: &[PciDevice]) -> Vec<IdeDevice> {
    let mut channels: Vec<IdeChannelPorts> = Vec::new();

    for pci_dev in pci_devices {
        if is_ide_controller(pci_dev) {
            pci_dev.enable_bus_mastering();
            for ch in ide_channels_from_pci(pci_dev) {
                if !channels.contains(&ch) {
                    channels.push(ch);
                }
            }
        }
    }

    // Always probe standard legacy Primary & Secondary ISA channels if not already listed.
    for std_ch in [IdeChannelPorts::PRIMARY, IdeChannelPorts::SECONDARY] {
        if !channels.contains(&std_ch) {
            channels.push(std_ch);
        }
    }

    let mut found = Vec::new();
    for (ch_idx, ch) in channels.iter().enumerate() {
        for drive in [IdeDriveSelect::Master, IdeDriveSelect::Slave] {
            if let Some(dev) = probe_drive(*ch, drive, ch_idx) {
                found.push(dev);
            }
        }
    }
    found
}
