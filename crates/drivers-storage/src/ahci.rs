//! Native SATA 1/2/3 AHCI (`PCI 01:06:01`) and SATAPI Optical CD-ROM Driver.
//!
//! Features:
//! - PCI BAR5 (ABAR) MMIO mapping with BIOS/OS Handoff (`BOHC`), `GHC.AE` enable, and `PI` port scan.
//! - `PxSSTS` negotiated link speed detection (`Gen1 1.5 Gbps`, `Gen2 3.0 Gbps`, `Gen3 6.0 Gbps` -> `sata_gen: 1..=3`).
//! - Signature classification (`SATA = 0x0000_0101`, `SATAPI = 0xEB14_0101`, SEMB, Port Multiplier).
//! - Clean port stop (`PxCMD.ST/FRE = 0`), DMA allocation via `kernel_mm::frame::alloc_contiguous`
//!   (1 KiB-aligned command list, 256B-aligned FIS receive buffer, 128B-aligned command tables + PRDT),
//!   and safe port restart (`FRE | ST`).
//! - Full SATA disk support: `IDENTIFY DEVICE (0xEC)`, `READ DMA EXT (0x25)`, `WRITE DMA EXT (0x35)`,
//!   and `FLUSH CACHE EXT (0xEA)` with strict bounded polling timeouts (never hangs).
//! - Full SATAPI CD-ROM support: `IDENTIFY PACKET DEVICE (0xA1)` + `PACKET (0xA0)` with 12-byte SCSI
//!   `TEST UNIT READY (0x00)`, `READ CAPACITY(10) (0x25)`, and `READ(10) (0x28)` for 2048-byte `.iso` sectors.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem::{offset_of, size_of};

use astralis_abi::{BlockDevice, HalError, StorageBus, StorageDeviceInfo};
use drivers_platform::pci::{PciBarKind, PciDevice};

use crate::hw::{
    dma_fence, map_mmio_region, mmio_read_u32, mmio_write_u32, parse_ata_identify_bytes, DmaBuffer,
    SECTOR_SIZE_2048, SECTOR_SIZE_512,
};

// ============================================================================
// PCI & AHCI Specification Constants
// ============================================================================

/// PCI Class/Subclass/Prog-IF for SATA AHCI 1.0 Controllers (`01:06:01`).
pub const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
pub const PCI_SUBCLASS_SATA: u8 = 0x06;
pub const PCI_PROGIF_AHCI: u8 = 0x01;

/// PCI BAR index for AHCI Base Memory Register (ABAR).
pub const AHCI_BAR_INDEX: u8 = 5;

/// HBA Generic Host Control MMIO offsets.
pub const HBA_REG_CAP: u64 = 0x00;
pub const HBA_REG_GHC: u64 = 0x04;
pub const HBA_REG_IS: u64 = 0x08;
pub const HBA_REG_PI: u64 = 0x0C;
pub const HBA_REG_VS: u64 = 0x10;
pub const HBA_REG_CAP2: u64 = 0x24;
pub const HBA_REG_BOHC: u64 = 0x28;

/// HBA Capability / Control bits.
pub const CAP_S64A: u32 = 1 << 31;
pub const CAP_SSS: u32 = 1 << 27;
pub const CAP2_BOH: u32 = 1 << 0;
pub const GHC_HR: u32 = 1 << 0;
pub const GHC_IE: u32 = 1 << 1;
pub const GHC_AE: u32 = 1 << 31;
pub const BOHC_BOS: u32 = 1 << 0;
pub const BOHC_OOS: u32 = 1 << 1;
pub const BOHC_BB: u32 = 1 << 4;

/// Port MMIO base offset (`0x100 + port * 0x80`).
pub const PORT_MMIO_BASE: u64 = 0x100;
pub const PORT_MMIO_STRIDE: u64 = 0x80;

/// Per-port MMIO register offsets.
pub const PORT_REG_CLB: u64 = 0x00;
pub const PORT_REG_CLBU: u64 = 0x04;
pub const PORT_REG_FB: u64 = 0x08;
pub const PORT_REG_FBU: u64 = 0x0C;
pub const PORT_REG_IS: u64 = 0x10;
pub const PORT_REG_IE: u64 = 0x14;
pub const PORT_REG_CMD: u64 = 0x18;
pub const PORT_REG_TFD: u64 = 0x20;
pub const PORT_REG_SIG: u64 = 0x24;
pub const PORT_REG_SSTS: u64 = 0x28;
pub const PORT_REG_SCTL: u64 = 0x2C;
pub const PORT_REG_SERR: u64 = 0x30;
pub const PORT_REG_SACT: u64 = 0x34;
pub const PORT_REG_CI: u64 = 0x38;

/// `PxCMD` register bit masks.
pub const PXCMD_ST: u32 = 1 << 0;
pub const PXCMD_SUD: u32 = 1 << 1;
pub const PXCMD_POD: u32 = 1 << 2;
pub const PXCMD_FRE: u32 = 1 << 4;
pub const PXCMD_FR: u32 = 1 << 14;
pub const PXCMD_CR: u32 = 1 << 15;
pub const PXCMD_ATAPI: u32 = 1 << 24;

/// `PxIS` fatal/error bit masks.
pub const PXIS_TFES: u32 = 1 << 30;
pub const PXIS_HBFS: u32 = 1 << 29;
pub const PXIS_HBDS: u32 = 1 << 28;
pub const PXIS_IFS: u32 = 1 << 27;
pub const PXIS_ERROR_MASK: u32 = PXIS_TFES | PXIS_HBFS | PXIS_HBDS | PXIS_IFS;

/// `PxTFD` status bit masks.
pub const ATA_DEV_ERR: u32 = 1 << 0;
pub const ATA_DEV_DRQ: u32 = 1 << 3;
pub const ATA_DEV_BUSY: u32 = 1 << 7;

/// AHCI port device signatures (`PxSIG`).
pub const SATA_SIG_ATA: u32 = 0x0000_0101;
pub const SATA_SIG_ATAPI: u32 = 0xEB14_0101;
pub const SATA_SIG_SEMB: u32 = 0xC33C_0101;
pub const SATA_SIG_PM: u32 = 0x9669_0101;

/// SATA FIS types.
pub const FIS_TYPE_REG_H2D: u8 = 0x27;
pub const FIS_TYPE_REG_D2H: u8 = 0x34;
pub const FIS_TYPE_DMA_ACT: u8 = 0x39;
pub const FIS_TYPE_DMA_SETUP: u8 = 0x41;
pub const FIS_TYPE_DATA: u8 = 0x46;
pub const FIS_TYPE_PIO_SETUP: u8 = 0x5F;

/// ATA / ATAPI Command Opcodes.
pub const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
pub const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
pub const ATA_CMD_PACKET: u8 = 0xA0;
pub const ATA_CMD_IDENTIFY_PACKET: u8 = 0xA1;
pub const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;
pub const ATA_CMD_IDENTIFY: u8 = 0xEC;

/// SCSI Command Opcodes wrapped inside ATAPI `PACKET (0xA0)`.
pub const SCSI_CMD_TEST_UNIT_READY: u8 = 0x00;
pub const SCSI_CMD_READ_CAPACITY_10: u8 = 0x25;
pub const SCSI_CMD_READ_10: u8 = 0x28;

/// `HbaCmdHeader::flags` bit masks.
pub const CMD_HDR_ATAPI: u16 = 1 << 5;
pub const CMD_HDR_WRITE: u16 = 1 << 6;
pub const CMD_HDR_PREFETCHABLE: u16 = 1 << 7;

/// `HbaPrdtEntry::dbc_and_flags` Interrupt-on-Completion flag.
pub const PRDT_IOC: u32 = 1 << 31;

/// Bounded polling limits so missing/broken controllers can never hang the kernel.
const AHCI_BOHC_POLL_LIMIT: usize = 500_000;
const AHCI_PORT_STATE_POLL_LIMIT: usize = 1_000_000;
const AHCI_CMD_POLL_LIMIT: usize = 5_000_000;

/// DMA layout offsets inside the 3-page (`12 KiB`) per-port control block:
/// - `0x0000..0x0400`: 32 × 32B `HbaCmdHeader` (1 KiB, 4 KiB-aligned >= 1 KiB required)
/// - `0x0400..0x0500`: 256B `HbaReceivedFis` (1 KiB-aligned >= 256B required)
/// - `0x1000..0x3000`: 32 × 256B `HbaCmdTable` (each 256B-aligned >= 128B required)
const PORT_CTRL_PAGES: usize = 3;
const PORT_CLB_OFFSET: usize = 0x0000;
const PORT_FB_OFFSET: usize = 0x0400;
const PORT_CTBA_BASE_OFFSET: usize = 0x1000;
const PORT_CTBA_STRIDE: usize = size_of::<HbaCmdTable>();

/// Per-port DMA bounce buffer size: 16 pages = 64 KiB (128 × 512B sectors or 32 × 2048B sectors).
const PORT_BOUNCE_PAGES: usize = 16;

// ============================================================================
// AHCI Specification DMA Data Structures (`#[repr(C)]`)
// ============================================================================

/// AHCI Command Header entry (32 bytes; 32 entries form the 1 KiB Command List).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HbaCmdHeader {
    /// Bits `4:0` = CFL (Command FIS Length in DWORDs), Bit `5` = ATAPI, Bit `6` = Write,
    /// Bit `7` = Prefetchable, Bit `8` = Reset, Bit `9` = BIST, Bit `10` = Clear Busy,
    /// Bits `15:12` = Port Multiplier Port.
    pub flags: u16,
    /// Number of Physical Region Descriptor Table entries (`PRDTL`).
    pub prdtl: u16,
    /// Physical Region Descriptor Byte Count transferred by HBA (`PRDBC`).
    pub prdbc: u32,
    /// Command Table Descriptor Base Address lower 32 bits (128-byte aligned).
    pub ctba: u32,
    /// Command Table Descriptor Base Address upper 32 bits.
    pub ctbau: u32,
    pub reserved: [u32; 4],
}

/// AHCI Physical Region Descriptor Table (PRDT) Entry (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HbaPrdtEntry {
    /// Data Base Address lower 32 bits (2-byte aligned).
    pub dba: u32,
    /// Data Base Address upper 32 bits.
    pub dbau: u32,
    pub reserved: u32,
    /// Bits `21:0` = Data Byte Count (`byte_count - 1`, must be odd), Bit `31` = Interrupt on Completion.
    pub dbc_and_flags: u32,
}

impl HbaPrdtEntry {
    /// Constructs a PRDT entry targeting physical address `phys` for `byte_count` bytes.
    pub const fn new(phys: u64, byte_count: usize, interrupt: bool) -> Self {
        let dbc = if byte_count > 0 {
            ((byte_count - 1) as u32) & 0x003F_FFFF
        } else {
            0
        };
        Self {
            dba: (phys & 0xFFFF_FFFE) as u32,
            dbau: (phys >> 32) as u32,
            reserved: 0,
            dbc_and_flags: dbc | if interrupt { PRDT_IOC } else { 0 },
        }
    }
}

/// AHCI Command Table (128-byte fixed header + 8 inline PRDT entries = 256 bytes, 128B aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HbaCmdTable {
    /// Command FIS area (`0x00..0x40`).
    pub cfis: [u8; 64],
    /// ATAPI SCSI Command packet (`0x40..0x50`, 12 or 16 bytes).
    pub acmd: [u8; 16],
    /// Reserved padding (`0x50..0x80`).
    pub reserved: [u8; 48],
    /// Physical Region Descriptor Table (`0x80..0x100`).
    pub prdt: [HbaPrdtEntry; 8],
}

impl Default for HbaCmdTable {
    fn default() -> Self {
        Self {
            cfis: [0; 64],
            acmd: [0; 16],
            reserved: [0; 48],
            prdt: [HbaPrdtEntry::default(); 8],
        }
    }
}

/// SATA Register Host-to-Device FIS (`FIS_TYPE_REG_H2D = 0x27`, 20 bytes = 5 DWORDs).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FisRegH2D {
    pub fis_type: u8,
    pub pmport_c: u8,
    pub command: u8,
    pub feature_lo: u8,
    pub lba0: u8,
    pub lba1: u8,
    pub lba2: u8,
    pub device: u8,
    pub lba3: u8,
    pub lba4: u8,
    pub lba5: u8,
    pub feature_hi: u8,
    pub count_lo: u8,
    pub count_hi: u8,
    pub icc: u8,
    pub control: u8,
    pub reserved: [u8; 4],
}

/// AHCI Received FIS memory region (`256` bytes, 256-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HbaReceivedFis {
    /// DMA Setup FIS (`0x00..0x1C`) + 4 bytes padding.
    pub dsfis: [u8; 32],
    /// PIO Setup FIS (`0x20..0x34`) + 12 bytes padding.
    pub psfis: [u8; 32],
    /// D2H Register FIS (`0x40..0x54`) + 4 bytes padding.
    pub rfis: [u8; 24],
    /// Set Device Bits FIS (`0x58..0x60`).
    pub sdbfis: [u8; 8],
    /// Unknown FIS (`0x60..0xA0`).
    pub ufis: [u8; 64],
    /// Reserved (`0xA0..0x100`).
    pub reserved: [u8; 96],
}

impl Default for HbaReceivedFis {
    fn default() -> Self {
        Self {
            dsfis: [0; 32],
            psfis: [0; 32],
            rfis: [0; 24],
            sdbfis: [0; 8],
            ufis: [0; 64],
            reserved: [0; 96],
        }
    }
}

// Compile-time AHCI 1.3.1 binary layout assertions.
const _: () = {
    assert!(size_of::<HbaCmdHeader>() == 32);
    assert!(size_of::<HbaPrdtEntry>() == 16);
    assert!(size_of::<HbaCmdTable>() == 256);
    assert!(offset_of!(HbaCmdTable, acmd) == 0x40);
    assert!(offset_of!(HbaCmdTable, prdt) == 0x80);
    assert!(size_of::<FisRegH2D>() == 20);
    assert!(size_of::<HbaReceivedFis>() == 256);
    assert!(offset_of!(HbaReceivedFis, psfis) == 0x20);
    assert!(offset_of!(HbaReceivedFis, rfis) == 0x40);
    assert!(offset_of!(HbaReceivedFis, sdbfis) == 0x58);
    assert!(offset_of!(HbaReceivedFis, ufis) == 0x60);
};

// ============================================================================
// Pure Protocol Decoding & CDB Builders (Host-Testable!)
// ============================================================================

/// Classification of an AHCI port based on `PxSIG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SataPortType {
    None,
    Sata,
    Satapi,
    Semb,
    PortMultiplier,
}

/// Decoded `PxSSTS` (Serial ATA Status) physical link state and SATA generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SataLinkStatus {
    /// Device Detection (`3` = device present and Phy communication established).
    pub det: u8,
    /// Current Interface Speed (`1` = Gen1 1.5Gb/s, `2` = Gen2 3.0Gb/s, `3` = Gen3 6.0Gb/s).
    pub spd: u8,
    /// Interface Power Management (`1` = Active).
    pub ipm: u8,
    /// Normalized SATA generation (`1..=3`, or `0` when link is down/unknown).
    pub sata_gen: u8,
}

impl SataLinkStatus {
    /// Returns `true` when an active device with established Phy communication is present.
    pub const fn is_active(&self) -> bool {
        self.det == 3 && self.ipm == 1
    }

    /// Human-readable SATA link speed string for hardware inventory / Device Manager.
    pub const fn link_speed_str(&self) -> &'static str {
        match self.sata_gen {
            1 => "SATA Gen1 (1.5 Gbps)",
            2 => "SATA Gen2 (3.0 Gbps)",
            3 => "SATA Gen3 (6.0 Gbps)",
            _ => "SATA",
        }
    }
}

/// Decodes a raw AHCI `PxSSTS` register into [`SataLinkStatus`].
pub const fn decode_ssts(ssts: u32) -> SataLinkStatus {
    let det = (ssts & 0x0F) as u8;
    let spd = ((ssts >> 4) & 0x0F) as u8;
    let ipm = ((ssts >> 8) & 0x0F) as u8;
    let sata_gen = match spd {
        1 => 1,
        2 => 2,
        3 => 3,
        _ => 0,
    };
    SataLinkStatus {
        det,
        spd,
        ipm,
        sata_gen,
    }
}

/// Classifies an AHCI port device signature (`PxSIG`).
pub const fn classify_port_signature(sig: u32) -> SataPortType {
    match sig {
        SATA_SIG_ATA => SataPortType::Sata,
        SATA_SIG_ATAPI => SataPortType::Satapi,
        SATA_SIG_SEMB => SataPortType::Semb,
        SATA_SIG_PM => SataPortType::PortMultiplier,
        _ => SataPortType::None,
    }
}

/// Returns `true` if `dev` is a PCI SATA AHCI controller (`Class 01, Subclass 06, Prog-IF 01`).
pub const fn is_ahci_controller(dev: &PciDevice) -> bool {
    dev.class_code == PCI_CLASS_MASS_STORAGE
        && dev.subclass == PCI_SUBCLASS_SATA
        && dev.prog_if == PCI_PROGIF_AHCI
}

/// Builds a 20-byte Register Host-to-Device Command FIS (`0x27`) for LBA48 ATA commands.
pub const fn build_ata_h2d_fis(command: u8, lba: u64, sector_count: u16, device_reg: u8) -> FisRegH2D {
    FisRegH2D {
        fis_type: FIS_TYPE_REG_H2D,
        pmport_c: 0x80, // Command FIS (C=1, PM Port=0)
        command,
        feature_lo: 0,
        lba0: (lba & 0xFF) as u8,
        lba1: ((lba >> 8) & 0xFF) as u8,
        lba2: ((lba >> 16) & 0xFF) as u8,
        device: device_reg,
        lba3: ((lba >> 24) & 0xFF) as u8,
        lba4: ((lba >> 32) & 0xFF) as u8,
        lba5: ((lba >> 40) & 0xFF) as u8,
        feature_hi: 0,
        count_lo: (sector_count & 0xFF) as u8,
        count_hi: ((sector_count >> 8) & 0xFF) as u8,
        icc: 0,
        control: 0,
        reserved: [0; 4],
    }
}

/// Builds a Register H2D FIS for ATAPI `PACKET (0xA0)` commands.
pub const fn build_atapi_packet_fis(byte_count: u16, use_dma: bool) -> FisRegH2D {
    FisRegH2D {
        fis_type: FIS_TYPE_REG_H2D,
        pmport_c: 0x80,
        command: ATA_CMD_PACKET,
        feature_lo: if use_dma { 0x01 } else { 0x00 },
        lba0: 0,
        lba1: (byte_count & 0xFF) as u8,
        lba2: ((byte_count >> 8) & 0xFF) as u8,
        device: 0,
        lba3: 0,
        lba4: 0,
        lba5: 0,
        feature_hi: 0,
        count_lo: 0,
        count_hi: 0,
        icc: 0,
        control: 0,
        reserved: [0; 4],
    }
}

/// Builds a 12-byte SCSI `READ(10)` (`0x28`) CDB for optical CD/DVD sectors.
pub const fn build_scsi_read10_cdb(lba: u32, sector_count: u16) -> [u8; 12] {
    [
        SCSI_CMD_READ_10,
        0,
        ((lba >> 24) & 0xFF) as u8,
        ((lba >> 16) & 0xFF) as u8,
        ((lba >> 8) & 0xFF) as u8,
        (lba & 0xFF) as u8,
        0,
        ((sector_count >> 8) & 0xFF) as u8,
        (sector_count & 0xFF) as u8,
        0,
        0,
        0,
    ]
}

/// Builds a 12-byte SCSI `READ CAPACITY(10)` (`0x25`) CDB.
pub const fn build_scsi_read_capacity10_cdb() -> [u8; 12] {
    [SCSI_CMD_READ_CAPACITY_10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Parses an 8-byte SCSI `READ CAPACITY(10)` response into `(total_sectors, sector_size_bytes)`.
pub const fn parse_scsi_read_capacity10(resp: &[u8; 8]) -> (u64, u32) {
    let last_lba = u32::from_be_bytes([resp[0], resp[1], resp[2], resp[3]]);
    let block_len = u32::from_be_bytes([resp[4], resp[5], resp[6], resp[7]]);
    let sector_size = if block_len >= 512 && block_len.is_power_of_two() && block_len <= 65536 {
        block_len
    } else {
        SECTOR_SIZE_2048 as u32
    };
    let total_sectors = if last_lba == u32::MAX {
        0
    } else {
        (last_lba as u64) + 1
    };
    (total_sectors, sector_size)
}

// ============================================================================
// AHCI Port & Device Driver Implementation
// ============================================================================

/// Summary metadata for a discovered AHCI HBA controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AhciControllerInfo {
    pub abar_phys: u64,
    pub version: u32,
    pub port_count: u8,
    pub command_slots: u8,
    pub supports_64bit: bool,
    pub max_gen_supported: u8,
    pub ports_implemented: u32,
}

/// Concrete block device for a single active SATA disk or SATAPI CD-ROM behind an AHCI HBA.
pub struct AhciDevice {
    port_mmio: u64,
    port_num: u8,
    port_type: SataPortType,
    sata_gen: u8,
    command_slots: u8,
    ctrl_dma: DmaBuffer,
    bounce_dma: DmaBuffer,
    sector_size: usize,
    total_sectors: u64,
    info: StorageDeviceInfo,
}

// Safety: `AhciDevice` uniquely owns its AHCI port DMA buffers and serializes register access via `&mut self`.
unsafe impl Send for AhciDevice {}

impl AhciDevice {
    /// Returns the AHCI port index (`0..32`).
    pub const fn port_number(&self) -> u8 {
        self.port_num
    }

    /// Returns the classified port type (`Sata` or `Satapi`).
    pub const fn port_type(&self) -> SataPortType {
        self.port_type
    }

    /// Returns the negotiated SATA link generation (`1` = 1.5Gb/s, `2` = 3Gb/s, `3` = 6Gb/s).
    pub const fn sata_gen(&self) -> u8 {
        self.sata_gen
    }

    /// Assigns the manager-level device ID and canonical name (e.g. `sda`, `sr0`).
    pub fn set_identity(&mut self, id: u32, name: String) {
        self.info.id = id;
        self.info.name = name;
    }

    #[inline]
    unsafe fn read_port(&self, reg: u64) -> u32 {
        mmio_read_u32(self.port_mmio + reg)
    }

    #[inline]
    unsafe fn write_port(&self, reg: u64, val: u32) {
        mmio_write_u32(self.port_mmio + reg, val);
    }

    /// Waits boundedly for `BSY` and `DRQ` to clear in `PxTFD`, then finds a free command slot.
    fn acquire_slot(&self) -> Result<u8, HalError> {
        unsafe {
            let mut ready = false;
            for _ in 0..AHCI_CMD_POLL_LIMIT {
                if (self.read_port(PORT_REG_TFD) & (ATA_DEV_BUSY | ATA_DEV_DRQ)) == 0 {
                    ready = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !ready {
                return Err(HalError::Timeout);
            }

            let active = self.read_port(PORT_REG_SACT) | self.read_port(PORT_REG_CI);
            let slots = self.command_slots.clamp(1, 32);
            for slot in 0..slots {
                if (active & (1u32 << slot)) == 0 {
                    return Ok(slot);
                }
            }
            Err(HalError::Busy)
        }
    }

    /// Executes a single AHCI command on this port using the internal DMA bounce buffer.
    ///
    /// When `transfer_bytes > 0`, `self.bounce_dma[..transfer_bytes]` is used as the DMA target/source.
    fn execute_command(
        &mut self,
        fis: &FisRegH2D,
        acmd: Option<&[u8; 12]>,
        transfer_bytes: usize,
        is_write: bool,
    ) -> Result<(), HalError> {
        if transfer_bytes > self.bounce_dma.byte_len() {
            return Err(HalError::InvalidParam);
        }
        if transfer_bytes > 0 && (transfer_bytes & 1) != 0 {
            return Err(HalError::InvalidParam);
        }

        let slot = self.acquire_slot()?;
        let slot_idx = slot as usize;

        unsafe {
            // Clear pending port interrupt & error flags before issuing command.
            self.write_port(PORT_REG_IS, 0xFFFF_FFFF);
            self.write_port(PORT_REG_SERR, 0xFFFF_FFFF);

            // Populate Command Table for `slot`.
            let ct_virt = self.ctrl_dma.virt()
                + (PORT_CTBA_BASE_OFFSET + slot_idx * PORT_CTBA_STRIDE) as u64;
            let ct_ptr = ct_virt as *mut HbaCmdTable;
            core::ptr::write_bytes(ct_ptr as *mut u8, 0, size_of::<HbaCmdTable>());

            let ct = &mut *ct_ptr;
            let fis_bytes = core::slice::from_raw_parts(
                fis as *const FisRegH2D as *const u8,
                size_of::<FisRegH2D>(),
            );
            ct.cfis[..fis_bytes.len()].copy_from_slice(fis_bytes);

            if let Some(cdb) = acmd {
                ct.acmd[..12].copy_from_slice(cdb);
            }

            let prdtl: u16 = if transfer_bytes > 0 {
                ct.prdt[0] = HbaPrdtEntry::new(self.bounce_dma.phys(), transfer_bytes, true);
                1
            } else {
                0
            };

            // Populate Command Header for `slot`.
            let clb_virt = self.ctrl_dma.virt() + PORT_CLB_OFFSET as u64;
            let hdr = &mut *(clb_virt as *mut HbaCmdHeader).add(slot_idx);
            let mut flags = (size_of::<FisRegH2D>() / 4) as u16; // CFL = 5 DWORDs
            if acmd.is_some() {
                flags |= CMD_HDR_ATAPI;
            }
            if is_write {
                flags |= CMD_HDR_WRITE;
            }
            hdr.flags = flags;
            hdr.prdtl = prdtl;
            hdr.prdbc = 0;

            // Ensure all command table, header, and bounce buffer writes reach RAM before CI doorbell.
            dma_fence();

            let mask = 1u32 << slot;
            self.write_port(PORT_REG_CI, mask);

            // Bounded poll for completion or fatal HBA/Task File error.
            let mut completed = false;
            for _ in 0..AHCI_CMD_POLL_LIMIT {
                let is_val = self.read_port(PORT_REG_IS);
                if (is_val & PXIS_ERROR_MASK) != 0 {
                    // Acknowledge error bits and fail cleanly.
                    self.write_port(PORT_REG_IS, is_val);
                    let _ = self.recover_port_after_error();
                    return Err(HalError::IoError);
                }
                if (self.read_port(PORT_REG_CI) & mask) == 0 {
                    completed = true;
                    break;
                }
                core::hint::spin_loop();
            }

            if !completed {
                return Err(HalError::Timeout);
            }

            let is_val = self.read_port(PORT_REG_IS);
            let tfd = self.read_port(PORT_REG_TFD);
            if (is_val & PXIS_ERROR_MASK) != 0 || (tfd & ATA_DEV_ERR) != 0 {
                self.write_port(PORT_REG_IS, is_val);
                let _ = self.recover_port_after_error();
                return Err(HalError::IoError);
            }

            // Ensure CPU observes HBA DMA writes into the bounce buffer.
            dma_fence();
            Ok(())
        }
    }

    /// Resets the port command engine cleanly after a task-file error so subsequent commands succeed.
    unsafe fn recover_port_after_error(&self) -> Result<(), HalError> {
        stop_port(self.port_mmio)?;
        self.write_port(PORT_REG_SERR, 0xFFFF_FFFF);
        self.write_port(PORT_REG_IS, 0xFFFF_FFFF);
        start_port(self.port_mmio)
    }

    /// Executes `IDENTIFY DEVICE (0xEC)` or `IDENTIFY PACKET DEVICE (0xA1)` and returns the 512B block.
    fn identify(&mut self, packet_device: bool) -> Result<[u8; 512], HalError> {
        let cmd = if packet_device {
            ATA_CMD_IDENTIFY_PACKET
        } else {
            ATA_CMD_IDENTIFY
        };
        let fis = build_ata_h2d_fis(cmd, 0, 0, 0);
        self.bounce_dma.zero();
        self.execute_command(&fis, None, 512, false)?;
        let mut out = [0u8; 512];
        out.copy_from_slice(&self.bounce_dma.as_slice()[..512]);
        Ok(out)
    }

    /// Executes SATAPI `TEST UNIT READY (0x00)` to clear initial power-on UNIT ATTENTION states.
    fn satapi_test_unit_ready(&mut self) -> Result<(), HalError> {
        let fis = build_atapi_packet_fis(0, false);
        let cdb = [SCSI_CMD_TEST_UNIT_READY; 12];
        self.execute_command(&fis, Some(&cdb), 0, false)
    }

    /// Executes SATAPI `READ CAPACITY(10) (0x25)` (DMA first, PIO fallback) to detect ISO capacity.
    fn satapi_read_capacity(&mut self) -> Result<(u64, u32), HalError> {
        let cdb = build_scsi_read_capacity10_cdb();
        // Clear any initial media-changed / unit-attention condition first.
        let _ = self.satapi_test_unit_ready();

        for &use_dma in &[true, false] {
            for _attempt in 0..2 {
                self.bounce_dma.zero();
                let fis = build_atapi_packet_fis(8, use_dma);
                if self.execute_command(&fis, Some(&cdb), 8, false).is_ok() {
                    let mut resp = [0u8; 8];
                    resp.copy_from_slice(&self.bounce_dma.as_slice()[..8]);
                    return Ok(parse_scsi_read_capacity10(&resp));
                }
            }
        }
        Err(HalError::IoError)
    }

    /// Reads 1 or more 2048-byte optical sectors via SATAPI `PACKET (0xA0)` + SCSI `READ(10) (0x28)`.
    fn read_satapi_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        if buf.is_empty() {
            return Ok(());
        }
        let sec_sz = self.sector_size;
        if buf.len() % sec_sz != 0 {
            return Err(HalError::InvalidParam);
        }
        let total_req = (buf.len() / sec_sz) as u64;
        if self.total_sectors > 0 {
            let end = lba.checked_add(total_req).ok_or(HalError::OutOfBounds)?;
            if end > self.total_sectors {
                return Err(HalError::OutOfBounds);
            }
        }
        if lba > u32::MAX as u64 {
            return Err(HalError::OutOfBounds);
        }

        // Cap at 16 optical sectors (32 KiB = 0x8000) so PIO byte-count fallback stays sector-aligned in u16.
        let max_sectors_per_io = (self.bounce_dma.byte_len() / sec_sz).clamp(1, 16);
        let mut cur_lba = lba;
        let mut offset = 0usize;

        while offset < buf.len() {
            let remaining_sectors = (buf.len() - offset) / sec_sz;
            let chunk_sectors = remaining_sectors.min(max_sectors_per_io).min(u16::MAX as usize);
            let chunk_bytes = chunk_sectors * sec_sz;
            let cdb = build_scsi_read10_cdb(cur_lba as u32, chunk_sectors as u16);

            // Try DMA transfer first (retrying once for initial UNIT ATTENTION), then PIO fallback.
            let fis_dma = build_atapi_packet_fis(chunk_bytes as u16, true);
            if self
                .execute_command(&fis_dma, Some(&cdb), chunk_bytes, false)
                .is_err()
            {
                let _ = self.satapi_test_unit_ready();
                if self
                    .execute_command(&fis_dma, Some(&cdb), chunk_bytes, false)
                    .is_err()
                {
                    let fis_pio = build_atapi_packet_fis(chunk_bytes as u16, false);
                    self.execute_command(&fis_pio, Some(&cdb), chunk_bytes, false)?;
                }
            }

            buf[offset..offset + chunk_bytes]
                .copy_from_slice(&self.bounce_dma.as_slice()[..chunk_bytes]);
            offset += chunk_bytes;
            cur_lba += chunk_sectors as u64;
        }
        Ok(())
    }

    /// Reads or writes sectors on a SATA disk using LBA48 `READ DMA EXT (0x25)` / `WRITE DMA EXT (0x35)`.
    fn rw_sata_sectors(
        &mut self,
        lba: u64,
        len: usize,
        src: Option<&[u8]>,
        mut dst: Option<&mut [u8]>,
    ) -> Result<(), HalError> {
        if len == 0 {
            return Ok(());
        }
        let sec_sz = self.sector_size;
        if len % sec_sz != 0 {
            return Err(HalError::InvalidParam);
        }
        let req_sectors = (len / sec_sz) as u64;
        let end = lba.checked_add(req_sectors).ok_or(HalError::OutOfBounds)?;
        if end > self.total_sectors {
            return Err(HalError::OutOfBounds);
        }

        let is_write = src.is_some();
        let cmd = if is_write {
            ATA_CMD_WRITE_DMA_EXT
        } else {
            ATA_CMD_READ_DMA_EXT
        };
        let max_sectors_per_io = (self.bounce_dma.byte_len() / sec_sz).max(1);

        let mut cur_lba = lba;
        let mut offset = 0usize;

        while offset < len {
            let remaining_sectors = (len - offset) / sec_sz;
            let chunk_sectors = remaining_sectors.min(max_sectors_per_io).min(u16::MAX as usize);
            let chunk_bytes = chunk_sectors * sec_sz;

            if let Some(ref s) = src {
                self.bounce_dma.as_mut_slice()[..chunk_bytes]
                    .copy_from_slice(&s[offset..offset + chunk_bytes]);
            }

            let fis = build_ata_h2d_fis(cmd, cur_lba, chunk_sectors as u16, 0x40);
            self.execute_command(&fis, None, chunk_bytes, is_write)?;

            if let Some(ref mut d) = dst {
                d[offset..offset + chunk_bytes]
                    .copy_from_slice(&self.bounce_dma.as_slice()[..chunk_bytes]);
            }

            offset += chunk_bytes;
            cur_lba += chunk_sectors as u64;
        }
        Ok(())
    }
}

impl BlockDevice for AhciDevice {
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
        match self.port_type {
            SataPortType::Sata => self.rw_sata_sectors(lba, buf.len(), None, Some(buf)),
            SataPortType::Satapi => self.read_satapi_sectors(lba, buf),
            _ => Err(HalError::NotSupported),
        }
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        match self.port_type {
            SataPortType::Sata => self.rw_sata_sectors(lba, buf.len(), Some(buf), None),
            SataPortType::Satapi => Err(HalError::ReadOnly),
            _ => Err(HalError::NotSupported),
        }
    }

    fn flush(&mut self) -> Result<(), HalError> {
        match self.port_type {
            SataPortType::Sata => {
                let fis = build_ata_h2d_fis(ATA_CMD_FLUSH_CACHE_EXT, 0, 0, 0x40);
                self.execute_command(&fis, None, 0, false)
            }
            SataPortType::Satapi => Ok(()),
            _ => Err(HalError::NotSupported),
        }
    }

    fn is_read_only(&self) -> bool {
        self.info.read_only
    }
}

impl Drop for AhciDevice {
    fn drop(&mut self) {
        // Stop port DMA engine BEFORE `DmaBuffer` frees CLB/FB/CTBA frames!
        if self.port_mmio != 0 {
            unsafe {
                let _ = stop_port(self.port_mmio);
            }
        }
    }
}

// ============================================================================
// AHCI Controller Discovery & Port Initialization
// ============================================================================

/// Stops an AHCI port's command list & FIS receive DMA engines cleanly with bounded polling.
unsafe fn stop_port(port_mmio: u64) -> Result<(), HalError> {
    let mut cmd = mmio_read_u32(port_mmio + PORT_REG_CMD);
    cmd &= !PXCMD_ST;
    mmio_write_u32(port_mmio + PORT_REG_CMD, cmd);

    let mut cr_cleared = false;
    for _ in 0..AHCI_PORT_STATE_POLL_LIMIT {
        if (mmio_read_u32(port_mmio + PORT_REG_CMD) & PXCMD_CR) == 0 {
            cr_cleared = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !cr_cleared {
        return Err(HalError::Timeout);
    }

    let mut cmd = mmio_read_u32(port_mmio + PORT_REG_CMD);
    cmd &= !PXCMD_FRE;
    mmio_write_u32(port_mmio + PORT_REG_CMD, cmd);

    let mut fr_cleared = false;
    for _ in 0..AHCI_PORT_STATE_POLL_LIMIT {
        if (mmio_read_u32(port_mmio + PORT_REG_CMD) & PXCMD_FR) == 0 {
            fr_cleared = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !fr_cleared {
        return Err(HalError::Timeout);
    }
    Ok(())
}

/// Restarts an AHCI port's FIS receive & command list DMA engines (`FRE | ST`).
unsafe fn start_port(port_mmio: u64) -> Result<(), HalError> {
    let mut cr_ready = false;
    for _ in 0..AHCI_PORT_STATE_POLL_LIMIT {
        if (mmio_read_u32(port_mmio + PORT_REG_CMD) & PXCMD_CR) == 0 {
            cr_ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !cr_ready {
        return Err(HalError::Timeout);
    }

    let cmd = mmio_read_u32(port_mmio + PORT_REG_CMD);
    mmio_write_u32(port_mmio + PORT_REG_CMD, cmd | PXCMD_FRE);
    let cmd = mmio_read_u32(port_mmio + PORT_REG_CMD);
    mmio_write_u32(port_mmio + PORT_REG_CMD, cmd | PXCMD_ST);
    Ok(())
}

/// Probes a PCI SATA AHCI controller (`01:06:01`) and initializes all active SATA/SATAPI ports.
///
/// # Safety
/// `pci_dev` must describe a valid AHCI controller and `hhdm_offset` must be the active HHDM base.
pub unsafe fn probe_pci_controller(
    pci_dev: &PciDevice,
    hhdm_offset: u64,
) -> Result<(AhciControllerInfo, Vec<AhciDevice>), HalError> {
    if !is_ahci_controller(pci_dev) {
        return Err(HalError::NoDevice);
    }

    pci_dev.enable_bus_mastering();

    let bar = pci_dev
        .bar_address_and_size(AHCI_BAR_INDEX)
        .or_else(|| pci_dev.bar_address(AHCI_BAR_INDEX))
        .ok_or(HalError::NoDevice)?;
    if bar.kind != PciBarKind::Memory || bar.address == 0 {
        return Err(HalError::NoDevice);
    }

    let map_len = (bar.size as usize).max(0x2000);
    let abar_virt = map_mmio_region(bar.address, map_len, hhdm_offset);

    // 1. Perform BIOS/OS Handoff if supported (`CAP2.BOH == 1`).
    let cap2 = mmio_read_u32(abar_virt + HBA_REG_CAP2);
    if (cap2 & CAP2_BOH) != 0 {
        let bohc = mmio_read_u32(abar_virt + HBA_REG_BOHC);
        mmio_write_u32(abar_virt + HBA_REG_BOHC, bohc | BOHC_OOS);
        for _ in 0..AHCI_BOHC_POLL_LIMIT {
            let cur = mmio_read_u32(abar_virt + HBA_REG_BOHC);
            if (cur & BOHC_BOS) == 0 && (cur & BOHC_BB) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    // 2. Enable AHCI mode (`GHC.AE = 1`) and disable global interrupts for clean polling mode.
    let ghc = mmio_read_u32(abar_virt + HBA_REG_GHC);
    mmio_write_u32(abar_virt + HBA_REG_GHC, (ghc | GHC_AE) & !GHC_IE);
    // Clear any stale HBA interrupt status bits.
    let is_val = mmio_read_u32(abar_virt + HBA_REG_IS);
    if is_val != 0 {
        mmio_write_u32(abar_virt + HBA_REG_IS, is_val);
    }

    let cap = mmio_read_u32(abar_virt + HBA_REG_CAP);
    let vs = mmio_read_u32(abar_virt + HBA_REG_VS);
    let pi = mmio_read_u32(abar_virt + HBA_REG_PI);
    let port_count = ((cap & 0x1F) as u8) + 1;
    let command_slots = (((cap >> 8) & 0x1F) as u8) + 1;
    let supports_64bit = (cap & CAP_S64A) != 0;
    let max_gen_supported = ((cap >> 20) & 0x0F) as u8;

    let ctrl_info = AhciControllerInfo {
        abar_phys: bar.address,
        version: vs,
        port_count,
        command_slots,
        supports_64bit,
        max_gen_supported,
        ports_implemented: pi,
    };

    let mut devices = Vec::new();

    for port_num in 0..32u8 {
        if (pi & (1u32 << port_num)) == 0 {
            continue;
        }
        let port_mmio = abar_virt + PORT_MMIO_BASE + (port_num as u64) * PORT_MMIO_STRIDE;

        let ssts = mmio_read_u32(port_mmio + PORT_REG_SSTS);
        let link = decode_ssts(ssts);
        if !link.is_active() {
            continue;
        }

        let sig = mmio_read_u32(port_mmio + PORT_REG_SIG);
        let port_type = classify_port_signature(sig);
        if !matches!(port_type, SataPortType::Sata | SataPortType::Satapi) {
            continue;
        }

        if let Ok(dev) = init_port(
            port_mmio,
            port_num,
            port_type,
            link,
            command_slots,
            supports_64bit,
            hhdm_offset,
        ) {
            devices.push(dev);
        }
    }

    Ok((ctrl_info, devices))
}

unsafe fn init_port(
    port_mmio: u64,
    port_num: u8,
    port_type: SataPortType,
    link: SataLinkStatus,
    command_slots: u8,
    supports_64bit: bool,
    hhdm_offset: u64,
) -> Result<AhciDevice, HalError> {
    // 1. Stop command engine before rebasing DMA structures.
    stop_port(port_mmio)?;

    // 2. Allocate DMA control block (CLB + FB + 32 Command Tables) and 64 KiB bounce buffer.
    let ctrl_dma = DmaBuffer::alloc(PORT_CTRL_PAGES, 1, hhdm_offset, !supports_64bit)?;
    let bounce_dma = DmaBuffer::alloc(PORT_BOUNCE_PAGES, 1, hhdm_offset, !supports_64bit)?;

    let clb_phys = ctrl_dma.phys() + PORT_CLB_OFFSET as u64;
    let fb_phys = ctrl_dma.phys() + PORT_FB_OFFSET as u64;

    // Program Command List Base & FIS Receive Base.
    mmio_write_u32(port_mmio + PORT_REG_CLB, clb_phys as u32);
    mmio_write_u32(port_mmio + PORT_REG_CLBU, (clb_phys >> 32) as u32);
    mmio_write_u32(port_mmio + PORT_REG_FB, fb_phys as u32);
    mmio_write_u32(port_mmio + PORT_REG_FBU, (fb_phys >> 32) as u32);

    // Pre-link every command header slot `0..32` to its dedicated 256B-aligned `HbaCmdTable`.
    let clb_ptr = (ctrl_dma.virt() + PORT_CLB_OFFSET as u64) as *mut HbaCmdHeader;
    for slot in 0..32usize {
        let ctba_phys =
            ctrl_dma.phys() + (PORT_CTBA_BASE_OFFSET + slot * PORT_CTBA_STRIDE) as u64;
        let hdr = &mut *clb_ptr.add(slot);
        hdr.ctba = ctba_phys as u32;
        hdr.ctbau = (ctba_phys >> 32) as u32;
        hdr.prdtl = 0;
        hdr.prdbc = 0;
        hdr.flags = 0;
    }

    // Clear port errors & interrupts; disable port IRQs (polling mode).
    mmio_write_u32(port_mmio + PORT_REG_SERR, 0xFFFF_FFFF);
    mmio_write_u32(port_mmio + PORT_REG_IS, 0xFFFF_FFFF);
    mmio_write_u32(port_mmio + PORT_REG_IE, 0);

    // Configure ATAPI flag and ensure Spin-Up + Power-On are asserted.
    let mut cmd = mmio_read_u32(port_mmio + PORT_REG_CMD) | PXCMD_SUD | PXCMD_POD;
    if port_type == SataPortType::Satapi {
        cmd |= PXCMD_ATAPI;
    } else {
        cmd &= !PXCMD_ATAPI;
    }
    mmio_write_u32(port_mmio + PORT_REG_CMD, cmd);

    dma_fence();
    start_port(port_mmio)?;

    let mut device = AhciDevice {
        port_mmio,
        port_num,
        port_type,
        sata_gen: link.sata_gen,
        command_slots,
        ctrl_dma,
        bounce_dma,
        sector_size: if port_type == SataPortType::Satapi {
            SECTOR_SIZE_2048
        } else {
            SECTOR_SIZE_512
        },
        total_sectors: 0,
        info: StorageDeviceInfo::default(),
    };

    // 3. Identify device and determine sector geometry.
    let is_satapi = port_type == SataPortType::Satapi;
    let id_bytes = device.identify(is_satapi)?;
    let id = parse_ata_identify_bytes(&id_bytes);

    let (total_sectors, sector_size) = if is_satapi {
        match device.satapi_read_capacity() {
            Ok((sectors, sec_sz)) => (sectors, sec_sz as usize),
            Err(_) => (0, SECTOR_SIZE_2048),
        }
    } else {
        (id.total_sectors, (id.logical_sector_size as usize).max(SECTOR_SIZE_512))
    };

    let effective_gen = if link.sata_gen != 0 {
        link.sata_gen
    } else {
        id.max_sata_gen
    };
    let effective_link = SataLinkStatus {
        sata_gen: effective_gen,
        ..link
    };

    device.sata_gen = effective_gen;
    device.sector_size = sector_size;
    device.total_sectors = total_sectors;
    device.info = StorageDeviceInfo {
        id: 0,
        name: if is_satapi {
            format!("sr{}", port_num)
        } else {
            format!("sata{}", port_num)
        },
        model: if id.model.is_empty() {
            String::from(if is_satapi {
                "SATAPI Optical Drive"
            } else {
                "SATA AHCI Disk"
            })
        } else {
            id.model
        },
        serial: id.serial,
        bus: if is_satapi {
            StorageBus::Satapi
        } else {
            StorageBus::AhciSata
        },
        sector_size: sector_size as u32,
        total_sectors,
        read_only: is_satapi,
        removable: is_satapi || id.removable,
        is_ssd: id.is_ssd,
        link_speed: String::from(effective_link.link_speed_str()),
    };

    Ok(device)
}
