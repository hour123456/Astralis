//! Native NVMe (`PCI 01:08:02`) PCIe BAR0 MMIO Driver.
//!
//! Features:
//! - Reads `CAP` (`MQES`, `DSTRD`, `MPSMIN`, `TO`), masks legacy IRQs (`INTMS`), disables
//!   controller (`CC.EN = 0`) and waits boundedly for `CSTS.RDY = 0`.
//! - Allocates 4 KiB-aligned Admin SQ/CQ via `kernel_mm::frame::alloc_contiguous`, writes
//!   `AQA`/`ASQ`/`ACQ`, enables `CC` (`MPS=0`, `IOSQES=6`, `IOCQES=4`, `EN=1`), and waits
//!   boundedly for `CSTS.RDY = 1`.
//! - Executes `Identify Controller (CNS=1)` (model, serial, firmware, `MDTS`) and
//!   `Identify Namespace (CNS=0)` (LBA count & logical block size).
//! - Creates I/O Completion Queue (`0x05`) and I/O Submission Queue (`0x01`) with full
//!   PRP1 / PRP2 / PRP-List scatter-gather support.
//! - Implements `astralis_abi::BlockDevice` via NVMe `Read (0x02)`, `Write (0x01)`, and
//!   `Flush (0x00)` with doorbell writes and phase-tag completion polling.

use alloc::format;
use alloc::string::String;
use core::mem::size_of;

use astralis_abi::{BlockDevice, HalError, StorageBus, StorageDeviceInfo};
use drivers_platform::pci::{PciBarKind, PciDevice};
use kernel_mm::frame::PAGE_SIZE;

use crate::hw::{
    decode_padded_ascii, dma_fence, map_mmio_region, mmio_read_u32, mmio_read_u64, mmio_write_u32,
    mmio_write_u64, DmaBuffer, SECTOR_SIZE_512,
};

// ============================================================================
// PCI & NVMe Specification Constants
// ============================================================================

/// PCI Class/Subclass/Prog-IF for NVMe Express Controllers (`01:08:02`).
pub const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
pub const PCI_SUBCLASS_NVM: u8 = 0x08;
pub const PCI_PROGIF_NVME: u8 = 0x02;

/// NVMe Controller Register MMIO offsets (BAR0).
pub const NVME_REG_CAP: u64 = 0x00;
pub const NVME_REG_VS: u64 = 0x08;
pub const NVME_REG_INTMS: u64 = 0x0C;
pub const NVME_REG_INTMC: u64 = 0x10;
pub const NVME_REG_CC: u64 = 0x14;
pub const NVME_REG_CSTS: u64 = 0x1C;
pub const NVME_REG_AQA: u64 = 0x24;
pub const NVME_REG_ASQ: u64 = 0x28;
pub const NVME_REG_ACQ: u64 = 0x30;
pub const NVME_DOORBELL_BASE: u64 = 0x1000;

/// Controller Configuration (`CC`) bit fields.
pub const CC_EN: u32 = 1 << 0;
pub const CC_CSS_NVM: u32 = 0 << 4;
pub const CC_MPS_4K: u32 = 0 << 7;
pub const CC_AMS_RR: u32 = 0 << 11;
pub const CC_IOSQES_64B: u32 = 6 << 16; // 2^6 = 64 bytes
pub const CC_IOCQES_16B: u32 = 4 << 20; // 2^4 = 16 bytes

/// Controller Status (`CSTS`) bit fields.
pub const CSTS_RDY: u32 = 1 << 0;
pub const CSTS_CFS: u32 = 1 << 1;

/// NVMe Admin Command Opcodes.
pub const NVME_ADMIN_CREATE_IOSQ: u8 = 0x01;
pub const NVME_ADMIN_CREATE_IOCQ: u8 = 0x05;
pub const NVME_ADMIN_IDENTIFY: u8 = 0x06;

/// NVMe Identify `CNS` selector values (`CDW10[7:0]`).
pub const NVME_CNS_NAMESPACE: u32 = 0x00;
pub const NVME_CNS_CONTROLLER: u32 = 0x01;

/// NVMe NVM I/O Command Opcodes.
pub const NVME_NVM_FLUSH: u8 = 0x00;
pub const NVME_NVM_WRITE: u8 = 0x01;
pub const NVME_NVM_READ: u8 = 0x02;

/// Bounded polling limits so unresponsive NVMe controllers never hang the kernel.
const NVME_RDY_POLL_LIMIT: usize = 10_000_000;
const NVME_CMD_POLL_LIMIT: usize = 10_000_000;

/// Queue capacities (fit cleanly inside 1 × 4 KiB page each: 64 × 64B = 4096B, 64 × 16B = 1024B).
const MAX_ADMIN_QUEUE_ENTRIES: u16 = 64;
const MAX_IO_QUEUE_ENTRIES: u16 = 64;

/// I/O bounce buffer pages (16 × 4 KiB = 64 KiB max per command).
const NVME_BOUNCE_PAGES: usize = 16;

// ============================================================================
// NVMe Queue Entry Structures (`#[repr(C)]`)
// ============================================================================

/// NVMe Submission Queue Entry (64 bytes exact per NVMe 1.4/2.0 §4.2).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NvmeSubmissionEntry {
    /// CDW0: `Opcode[7:0] | Fuse[9:8] | PSDT[15:14] | CID[31:16]`.
    pub cdw0: u32,
    /// Namespace Identifier (`NSID`).
    pub nsid: u32,
    pub cdw2: u32,
    pub cdw3: u32,
    /// Metadata Pointer (`MPTR`).
    pub mptr: u64,
    /// Data Pointer PRP Entry 1 (`PRP1`).
    pub prp1: u64,
    /// Data Pointer PRP Entry 2 (`PRP2` or PRP List physical address).
    pub prp2: u64,
    pub cdw10: u32,
    pub cdw11: u32,
    pub cdw12: u32,
    pub cdw13: u32,
    pub cdw14: u32,
    pub cdw15: u32,
}

impl NvmeSubmissionEntry {
    /// Constructs a zeroed command entry with `opcode`, `cid`, and `nsid`.
    pub const fn new(opcode: u8, cid: u16, nsid: u32) -> Self {
        Self {
            cdw0: (opcode as u32) | ((cid as u32) << 16),
            nsid,
            cdw2: 0,
            cdw3: 0,
            mptr: 0,
            prp1: 0,
            prp2: 0,
            cdw10: 0,
            cdw11: 0,
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        }
    }

    #[inline]
    pub const fn opcode(&self) -> u8 {
        (self.cdw0 & 0xFF) as u8
    }

    #[inline]
    pub const fn cid(&self) -> u16 {
        ((self.cdw0 >> 16) & 0xFFFF) as u16
    }
}

/// NVMe Completion Queue Entry (16 bytes exact per NVMe 1.4/2.0 §4.6).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NvmeCompletionEntry {
    /// DW0: Command-specific completion payload.
    pub dw0: u32,
    /// DW1: Reserved.
    pub dw1: u32,
    /// DW2[15:0]: Submission Queue Head Pointer (`SQHD`).
    pub sq_head: u16,
    /// DW2[31:16]: Submission Queue Identifier (`SQID`).
    pub sq_id: u16,
    /// DW3[15:0]: Command Identifier (`CID`).
    pub cid: u16,
    /// DW3[31:16]: Bit `0` = Phase Tag (`P`), Bits `15:1` = Status Field (`SF`).
    pub status: u16,
}

impl NvmeCompletionEntry {
    /// Returns the Phase Tag bit (`P`).
    #[inline]
    pub const fn phase(&self) -> bool {
        (self.status & 1) != 0
    }

    /// Returns the 15-bit Status Field (`SF = status >> 1`); `0` indicates success.
    #[inline]
    pub const fn status_field(&self) -> u16 {
        self.status >> 1
    }

    /// Returns `true` when the command completed with status code `0` (success).
    #[inline]
    pub const fn is_success(&self) -> bool {
        (self.status >> 1) == 0
    }
}

// Compile-time NVMe binary structure size assertions.
const _: () = {
    assert!(size_of::<NvmeSubmissionEntry>() == 64);
    assert!(size_of::<NvmeCompletionEntry>() == 16);
};

// ============================================================================
// Pure Register & Identify Payload Decoders (Host-Testable!)
// ============================================================================

/// Decoded NVMe Controller Capabilities (`CAP`, 64-bit register at BAR0 + `0x00`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NvmeCap {
    /// Maximum Queue Entries Supported (0-based; actual max entries = `mqes + 1`).
    pub mqes: u16,
    /// Contiguous Queues Required (`CQR`).
    pub contiguous_queues_required: bool,
    /// Controller Ready Timeout in 500 ms units (`TO`).
    pub timeout_500ms: u8,
    /// Doorbell Stride exponent (`stride = 4 << dstrd` bytes).
    pub dstrd: u8,
    /// Minimum Memory Page Size exponent (`size = 1 << (12 + mps_min)`).
    pub mps_min: u8,
    /// Maximum Memory Page Size exponent (`size = 1 << (12 + mps_max)`).
    pub mps_max: u8,
}

impl NvmeCap {
    pub const fn decode(raw: u64) -> Self {
        Self {
            mqes: (raw & 0xFFFF) as u16,
            contiguous_queues_required: ((raw >> 16) & 1) != 0,
            timeout_500ms: ((raw >> 24) & 0xFF) as u8,
            dstrd: ((raw >> 32) & 0x0F) as u8,
            mps_min: ((raw >> 48) & 0x0F) as u8,
            mps_max: ((raw >> 52) & 0x0F) as u8,
        }
    }

    /// Actual maximum number of entries supported per queue (`mqes + 1`).
    pub const fn max_queue_entries(&self) -> u32 {
        (self.mqes as u32) + 1
    }

    /// Doorbell stride in bytes (`4 << dstrd`).
    pub const fn doorbell_stride(&self) -> u64 {
        4u64 << (self.dstrd as u64)
    }

    /// MMIO offset from BAR0 of Submission Queue `qid` Tail Doorbell.
    pub const fn sq_doorbell_offset(&self, qid: u16) -> u64 {
        NVME_DOORBELL_BASE + (2 * (qid as u64)) * self.doorbell_stride()
    }

    /// MMIO offset from BAR0 of Completion Queue `qid` Head Doorbell.
    pub const fn cq_doorbell_offset(&self, qid: u16) -> u64 {
        NVME_DOORBELL_BASE + (2 * (qid as u64) + 1) * self.doorbell_stride()
    }

    /// Minimum supported host page size in bytes (`4096 << mps_min`).
    pub const fn min_page_size(&self) -> usize {
        1usize << (12 + (self.mps_min as usize))
    }
}

/// Decoded NVMe Version (`VS`, 32-bit register at BAR0 + `0x08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NvmeVersion {
    pub major: u16,
    pub minor: u8,
    pub tertiary: u8,
}

impl NvmeVersion {
    pub const fn decode(raw: u32) -> Self {
        Self {
            major: ((raw >> 16) & 0xFFFF) as u16,
            minor: ((raw >> 8) & 0xFF) as u8,
            tertiary: (raw & 0xFF) as u8,
        }
    }
}

/// Returns the standard `CC` enable register value (`MPS=0`, `IOSQES=6`, `IOCQES=4`, `EN=1`).
pub const fn build_cc_enable() -> u32 {
    CC_EN | CC_CSS_NVM | CC_MPS_4K | CC_AMS_RR | CC_IOSQES_64B | CC_IOCQES_16B
}

/// Returns `true` if `dev` is a PCI NVMe Express controller (`Class 01, Subclass 08, Prog-IF 02`).
pub const fn is_nvme_controller(dev: &PciDevice) -> bool {
    dev.class_code == PCI_CLASS_MASS_STORAGE
        && dev.subclass == PCI_SUBCLASS_NVM
        && dev.prog_if == PCI_PROGIF_NVME
}

/// Decoded NVMe `Identify Controller (CNS=1)` metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvmeIdentifyController {
    pub pci_vendor_id: u16,
    pub serial: String,
    pub model: String,
    pub firmware: String,
    pub mdts: u8,
    pub num_namespaces: u32,
}

impl NvmeIdentifyController {
    pub fn parse(buf: &[u8; 4096]) -> Self {
        let pci_vendor_id = u16::from_le_bytes([buf[0], buf[1]]);
        let serial = decode_padded_ascii(&buf[4..24]);
        let model = decode_padded_ascii(&buf[24..64]);
        let firmware = decode_padded_ascii(&buf[64..72]);
        let mdts = buf[77];
        let num_namespaces = u32::from_le_bytes([buf[516], buf[517], buf[518], buf[519]]);

        Self {
            pci_vendor_id,
            serial,
            model,
            firmware,
            mdts,
            num_namespaces,
        }
    }

    /// Maximum single-command transfer byte size enforced by `MDTS` (clamped by `max_cap`).
    pub const fn max_transfer_bytes(&self, min_page_size: usize, max_cap: usize) -> usize {
        if self.mdts == 0 {
            return max_cap;
        }
        let shift = if self.mdts > 20 { 20 } else { self.mdts as u32 };
        let limit = min_page_size.saturating_mul(1usize << shift);
        if limit < max_cap {
            limit
        } else {
            max_cap
        }
    }
}

/// Decoded NVMe `Identify Namespace (CNS=0)` geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NvmeIdentifyNamespace {
    /// Total Namespace Size in logical blocks (`NSZE`).
    pub nsze: u64,
    /// Namespace Capacity in logical blocks (`NCAP`).
    pub ncap: u64,
    /// Active LBA Format index (`FLBAS[3:0]`).
    pub flbas_index: u8,
    /// Logical block size in bytes (`1 << LBADS`, e.g. 512 or 4096).
    pub sector_size: u32,
    /// Metadata size in bytes per LBA (`MS`).
    pub metadata_size: u16,
}

impl NvmeIdentifyNamespace {
    pub fn parse(buf: &[u8; 4096]) -> Self {
        let nsze = u64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]);
        let ncap = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        let flbas_index = buf[26] & 0x0F;
        let lbaf_off = 128 + (flbas_index as usize) * 4;
        let lbaf = u32::from_le_bytes([
            buf[lbaf_off],
            buf[lbaf_off + 1],
            buf[lbaf_off + 2],
            buf[lbaf_off + 3],
        ]);
        let metadata_size = (lbaf & 0xFFFF) as u16;
        let lbads = ((lbaf >> 16) & 0xFF) as u8;
        let sector_size = if (9..=16).contains(&lbads) {
            1u32 << lbads
        } else {
            SECTOR_SIZE_512 as u32
        };

        Self {
            nsze,
            ncap,
            flbas_index,
            sector_size,
            metadata_size,
        }
    }
}

/// Computes `(prp1, prp2)` for a physically contiguous DMA buffer of `byte_len` bytes starting at
/// `buf_phys` (4 KiB aligned), populating `prp_list_entries` when `byte_len > 2 * PAGE_SIZE`.
pub fn prepare_prp_contiguous(
    buf_phys: u64,
    byte_len: usize,
    prp_list_phys: u64,
    prp_list_entries: &mut [u64],
) -> Result<(u64, u64), HalError> {
    if byte_len == 0 {
        return Ok((0, 0));
    }
    let page_count = (byte_len + PAGE_SIZE - 1) / PAGE_SIZE;
    let prp1 = buf_phys;
    let prp2 = if page_count <= 1 {
        0
    } else if page_count == 2 {
        buf_phys + PAGE_SIZE as u64
    } else {
        let needed = page_count - 1;
        if needed > prp_list_entries.len() {
            return Err(HalError::InvalidParam);
        }
        for i in 0..needed {
            prp_list_entries[i] = buf_phys + ((i + 1) as u64) * (PAGE_SIZE as u64);
        }
        prp_list_phys
    };
    Ok((prp1, prp2))
}

// ============================================================================
// NVMe Submission/Completion Queue Pair & BlockDevice Driver
// ============================================================================

struct NvmeQueuePair {
    sq_dma: DmaBuffer,
    cq_dma: DmaBuffer,
    sq_len: u16,
    cq_len: u16,
    sq_tail: u16,
    cq_head: u16,
    cq_phase: bool,
    next_cid: u16,
    sq_doorbell: u64,
    cq_doorbell: u64,
}

impl NvmeQueuePair {
    fn new(
        qid: u16,
        entries: u16,
        mmio_base: u64,
        cap: &NvmeCap,
        hhdm_offset: u64,
    ) -> Result<Self, HalError> {
        let sq_dma = DmaBuffer::alloc(1, 1, hhdm_offset, false)?;
        let cq_dma = DmaBuffer::alloc(1, 1, hhdm_offset, false)?;
        Ok(Self {
            sq_dma,
            cq_dma,
            sq_len: entries,
            cq_len: entries,
            sq_tail: 0,
            cq_head: 0,
            cq_phase: true, // NVMe hardware initializes completions with Phase = 1 on first wrap.
            next_cid: 1,
            sq_doorbell: mmio_base + cap.sq_doorbell_offset(qid),
            cq_doorbell: mmio_base + cap.cq_doorbell_offset(qid),
        })
    }

    fn alloc_cid(&mut self) -> u16 {
        let cid = self.next_cid;
        self.next_cid = self.next_cid.wrapping_add(1);
        if self.next_cid == 0 {
            self.next_cid = 1;
        }
        cid
    }

    /// Submits one command, rings the SQ tail doorbell, polls CQ for phase match, and rings CQ head doorbell.
    fn submit_sync(&mut self, mut cmd: NvmeSubmissionEntry) -> Result<NvmeCompletionEntry, HalError> {
        let cid = self.alloc_cid();
        cmd.cdw0 = (cmd.cdw0 & 0x0000_FFFF) | ((cid as u32) << 16);

        unsafe {
            let sq_ptr = self.sq_dma.virt() as *mut NvmeSubmissionEntry;
            core::ptr::write_volatile(sq_ptr.add(self.sq_tail as usize), cmd);

            self.sq_tail += 1;
            if self.sq_tail >= self.sq_len {
                self.sq_tail = 0;
            }

            // Ensure SQE and payload DMA writes reach memory before ringing SQ Tail Doorbell.
            dma_fence();
            mmio_write_u32(self.sq_doorbell, self.sq_tail as u32);

            let cq_entry_ptr = (self.cq_dma.virt() as *const NvmeCompletionEntry)
                .add(self.cq_head as usize);
            let status_ptr = core::ptr::addr_of!((*cq_entry_ptr).status);
            let mut matched: Option<NvmeCompletionEntry> = None;

            for _ in 0..NVME_CMD_POLL_LIMIT {
                let status = core::ptr::read_volatile(status_ptr);
                if ((status & 1) != 0) == self.cq_phase {
                    dma_fence();
                    matched = Some(core::ptr::read_volatile(cq_entry_ptr));
                    break;
                }
                core::hint::spin_loop();
            }

            let cqe = matched.ok_or(HalError::Timeout)?;

            self.cq_head += 1;
            if self.cq_head >= self.cq_len {
                self.cq_head = 0;
                self.cq_phase = !self.cq_phase;
            }
            mmio_write_u32(self.cq_doorbell, self.cq_head as u32);
            dma_fence();

            if !cqe.is_success() || cqe.cid != cid {
                return Err(HalError::IoError);
            }
            Ok(cqe)
        }
    }
}

/// Concrete block device driver for an active NVMe namespace (`nvmeXnY`).
pub struct NvmeDevice {
    mmio_base: u64,
    nsid: u32,
    sector_size: usize,
    total_sectors: u64,
    max_transfer_bytes: usize,
    version: NvmeVersion,
    _admin_queue: NvmeQueuePair,
    io_queue: NvmeQueuePair,
    bounce_dma: DmaBuffer,
    prp_list_dma: DmaBuffer,
    info: StorageDeviceInfo,
}

// Safety: `NvmeDevice` uniquely owns its controller queues/DMA buffers and serializes access via `&mut self`.
unsafe impl Send for NvmeDevice {}

impl NvmeDevice {
    /// Returns the NVMe Namespace Identifier (`NSID`, typically `1`).
    pub const fn nsid(&self) -> u32 {
        self.nsid
    }

    /// Returns the decoded NVMe specification version (`major.minor.tertiary`).
    pub const fn nvme_version(&self) -> NvmeVersion {
        self.version
    }

    /// Updates manager-level device ID and canonical name (e.g. `nvme0n1`).
    pub fn set_identity(&mut self, id: u32, name: String) {
        self.info.id = id;
        self.info.name = name;
    }

    fn rw_blocks(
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
        let req_blocks = (len / sec_sz) as u64;
        let end = lba.checked_add(req_blocks).ok_or(HalError::OutOfBounds)?;
        if end > self.total_sectors {
            return Err(HalError::OutOfBounds);
        }

        let opcode = if src.is_some() {
            NVME_NVM_WRITE
        } else {
            NVME_NVM_READ
        };
        let max_bytes = self.max_transfer_bytes.min(self.bounce_dma.byte_len());
        let max_blocks_per_io = (max_bytes / sec_sz).clamp(1, u16::MAX as usize);

        let mut cur_lba = lba;
        let mut offset = 0usize;

        while offset < len {
            let rem_blocks = (len - offset) / sec_sz;
            let chunk_blocks = rem_blocks.min(max_blocks_per_io);
            let chunk_bytes = chunk_blocks * sec_sz;

            if let Some(s) = src {
                self.bounce_dma.as_mut_slice()[..chunk_bytes]
                    .copy_from_slice(&s[offset..offset + chunk_bytes]);
            }

            let prp_entries = unsafe {
                core::slice::from_raw_parts_mut(
                    self.prp_list_dma.virt() as *mut u64,
                    PAGE_SIZE / size_of::<u64>(),
                )
            };
            let (prp1, prp2) = prepare_prp_contiguous(
                self.bounce_dma.phys(),
                chunk_bytes,
                self.prp_list_dma.phys(),
                prp_entries,
            )?;

            let mut cmd = NvmeSubmissionEntry::new(opcode, 0, self.nsid);
            cmd.prp1 = prp1;
            cmd.prp2 = prp2;
            cmd.cdw10 = (cur_lba & 0xFFFF_FFFF) as u32;
            cmd.cdw11 = (cur_lba >> 32) as u32;
            // CDW12[15:0] = NLB (0-based Number of Logical Blocks).
            cmd.cdw12 = (chunk_blocks - 1) as u32;

            self.io_queue.submit_sync(cmd)?;

            if let Some(ref mut d) = dst {
                d[offset..offset + chunk_bytes]
                    .copy_from_slice(&self.bounce_dma.as_slice()[..chunk_bytes]);
            }

            offset += chunk_bytes;
            cur_lba += chunk_blocks as u64;
        }

        Ok(())
    }
}

impl BlockDevice for NvmeDevice {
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
        self.rw_blocks(lba, buf.len(), None, Some(buf))
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        self.rw_blocks(lba, buf.len(), Some(buf), None)
    }

    fn flush(&mut self) -> Result<(), HalError> {
        let cmd = NvmeSubmissionEntry::new(NVME_NVM_FLUSH, 0, self.nsid);
        self.io_queue.submit_sync(cmd)?;
        Ok(())
    }

    fn is_read_only(&self) -> bool {
        false
    }
}

impl Drop for NvmeDevice {
    fn drop(&mut self) {
        // Disable NVMe controller before dropping SQ/CQ DMA frames so hardware halts DMA cleanly.
        if self.mmio_base != 0 {
            unsafe {
                let cc = mmio_read_u32(self.mmio_base + NVME_REG_CC);
                if (cc & CC_EN) != 0 {
                    mmio_write_u32(self.mmio_base + NVME_REG_CC, cc & !CC_EN);
                    for _ in 0..100_000 {
                        if (mmio_read_u32(self.mmio_base + NVME_REG_CSTS) & CSTS_RDY) == 0 {
                            break;
                        }
                        core::hint::spin_loop();
                    }
                }
            }
        }
    }
}

// ============================================================================
// NVMe Controller Initialization
// ============================================================================

/// Waits boundedly for `CSTS.RDY` to match `expect_ready`, aborting on `CSTS.CFS` or timeout.
unsafe fn wait_csts_ready(mmio_base: u64, expect_ready: bool) -> Result<(), HalError> {
    for _ in 0..NVME_RDY_POLL_LIMIT {
        let csts = mmio_read_u32(mmio_base + NVME_REG_CSTS);
        if (csts & CSTS_CFS) != 0 {
            return Err(HalError::IoError);
        }
        let is_ready = (csts & CSTS_RDY) != 0;
        if is_ready == expect_ready {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(HalError::Timeout)
}

/// Probes a PCI NVMe controller (`01:08:02`), initializes Admin & I/O queues, and returns an
/// active [`NvmeDevice`] bound to Namespace 1 (or the first active namespace).
///
/// # Safety
/// `pci_dev` must describe a valid NVMe controller and `hhdm_offset` must be the active HHDM base.
pub unsafe fn probe_pci_controller(
    pci_dev: &PciDevice,
    hhdm_offset: u64,
) -> Result<NvmeDevice, HalError> {
    if !is_nvme_controller(pci_dev) {
        return Err(HalError::NoDevice);
    }

    pci_dev.enable_bus_mastering();

    let bar0 = pci_dev
        .bar_address_and_size(0)
        .or_else(|| pci_dev.bar_address(0))
        .ok_or(HalError::NoDevice)?;
    if bar0.kind != PciBarKind::Memory || bar0.address == 0 {
        return Err(HalError::NoDevice);
    }

    let map_len = (bar0.size as usize).max(0x4000);
    let mmio_base = map_mmio_region(bar0.address, map_len, hhdm_offset);

    // 1. Read CAP and VS; verify 4 KiB memory page size is supported.
    let cap_raw = mmio_read_u64(mmio_base + NVME_REG_CAP);
    if cap_raw == 0 || cap_raw == u64::MAX {
        return Err(HalError::NoDevice);
    }
    let cap = NvmeCap::decode(cap_raw);
    let version = NvmeVersion::decode(mmio_read_u32(mmio_base + NVME_REG_VS));
    if cap.mps_min > 0 {
        return Err(HalError::NotSupported);
    }

    // 2. Mask interrupts for polling mode and cleanly disable controller (`CC.EN = 0`).
    mmio_write_u32(mmio_base + NVME_REG_INTMS, 0xFFFF_FFFF);
    let cc_cur = mmio_read_u32(mmio_base + NVME_REG_CC);
    if (cc_cur & CC_EN) != 0 {
        mmio_write_u32(mmio_base + NVME_REG_CC, cc_cur & !CC_EN);
    }
    wait_csts_ready(mmio_base, false)?;

    // 3. Allocate 4 KiB-aligned Admin SQ & CQ and configure AQA / ASQ / ACQ.
    let admin_entries = (cap.max_queue_entries().min(MAX_ADMIN_QUEUE_ENTRIES as u32) as u16).max(2);
    let mut admin_queue = NvmeQueuePair::new(0, admin_entries, mmio_base, &cap, hhdm_offset)?;

    let aqa = (((admin_entries - 1) as u32) << 16) | ((admin_entries - 1) as u32);
    mmio_write_u32(mmio_base + NVME_REG_AQA, aqa);
    mmio_write_u64(mmio_base + NVME_REG_ASQ, admin_queue.sq_dma.phys());
    mmio_write_u64(mmio_base + NVME_REG_ACQ, admin_queue.cq_dma.phys());
    dma_fence();

    // 4. Enable controller (`MPS=0, IOSQES=6, IOCQES=4, EN=1`) and wait for `CSTS.RDY = 1`.
    mmio_write_u32(mmio_base + NVME_REG_CC, build_cc_enable());
    wait_csts_ready(mmio_base, true)?;

    // 5. Identify Controller (`CNS = 1`).
    let mut id_dma = DmaBuffer::alloc(1, 1, hhdm_offset, false)?;
    let mut id_ctrl_cmd = NvmeSubmissionEntry::new(NVME_ADMIN_IDENTIFY, 0, 0);
    id_ctrl_cmd.prp1 = id_dma.phys();
    id_ctrl_cmd.cdw10 = NVME_CNS_CONTROLLER;
    admin_queue.submit_sync(id_ctrl_cmd)?;

    let mut id_buf = [0u8; 4096];
    id_buf.copy_from_slice(&id_dma.as_slice()[..4096]);
    let ctrl_id = NvmeIdentifyController::parse(&id_buf);

    // 6. Identify Namespace 1 (`CNS = 0`), scanning up to `NN.min(8)` if NSID 1 is inactive.
    let max_ns = ctrl_id.num_namespaces.clamp(1, 8);
    let mut active_ns: Option<(u32, NvmeIdentifyNamespace)> = None;
    for nsid in 1..=max_ns {
        id_dma.zero();
        let mut id_ns_cmd = NvmeSubmissionEntry::new(NVME_ADMIN_IDENTIFY, 0, nsid);
        id_ns_cmd.prp1 = id_dma.phys();
        id_ns_cmd.cdw10 = NVME_CNS_NAMESPACE;
        if admin_queue.submit_sync(id_ns_cmd).is_ok() {
            id_buf.copy_from_slice(&id_dma.as_slice()[..4096]);
            let ns = NvmeIdentifyNamespace::parse(&id_buf);
            if ns.nsze > 0 {
                active_ns = Some((nsid, ns));
                break;
            }
        }
    }
    let (nsid, ns_id) = active_ns.ok_or(HalError::NoDevice)?;

    // 7. Create I/O Completion Queue (`QID=1`, Admin Opcode `0x05`) and I/O Submission Queue (`QID=1`, `0x01`).
    let io_entries = (cap.max_queue_entries().min(MAX_IO_QUEUE_ENTRIES as u32) as u16).max(2);
    let io_queue = NvmeQueuePair::new(1, io_entries, mmio_base, &cap, hhdm_offset)?;

    let mut create_cq = NvmeSubmissionEntry::new(NVME_ADMIN_CREATE_IOCQ, 0, 0);
    create_cq.prp1 = io_queue.cq_dma.phys();
    create_cq.cdw10 = (((io_entries - 1) as u32) << 16) | 1; // QSIZE | QID=1
    create_cq.cdw11 = 1; // PC=1 (Physically Contiguous), IEN=0 (polling)
    admin_queue.submit_sync(create_cq)?;

    let mut create_sq = NvmeSubmissionEntry::new(NVME_ADMIN_CREATE_IOSQ, 0, 0);
    create_sq.prp1 = io_queue.sq_dma.phys();
    create_sq.cdw10 = (((io_entries - 1) as u32) << 16) | 1; // QSIZE | QID=1
    create_sq.cdw11 = (1 << 16) | 1; // CQID=1 | PC=1
    admin_queue.submit_sync(create_sq)?;

    // 8. Allocate I/O bounce buffer + PRP list page.
    let bounce_dma = DmaBuffer::alloc(NVME_BOUNCE_PAGES, 1, hhdm_offset, false)?;
    let prp_list_dma = DmaBuffer::alloc(1, 1, hhdm_offset, false)?;
    let max_transfer_bytes = ctrl_id.max_transfer_bytes(cap.min_page_size(), bounce_dma.byte_len());

    let info = StorageDeviceInfo {
        id: 0,
        name: format!("nvme0n{}", nsid),
        model: if ctrl_id.model.is_empty() {
            String::from("NVMe PCIe SSD")
        } else {
            ctrl_id.model
        },
        serial: ctrl_id.serial,
        bus: StorageBus::Nvme,
        sector_size: ns_id.sector_size,
        total_sectors: ns_id.nsze,
        read_only: false,
        removable: false,
        is_ssd: true,
        link_speed: format!("PCIe NVMe {}.{}", version.major, version.minor),
    };

    Ok(NvmeDevice {
        mmio_base,
        nsid,
        sector_size: ns_id.sector_size as usize,
        total_sectors: ns_id.nsze,
        max_transfer_bytes,
        version,
        _admin_queue: admin_queue,
        io_queue,
        bounce_dma,
        prp_list_dma,
        info,
    })
}
