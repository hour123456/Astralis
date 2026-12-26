//! Native VMware VMXNET3 (`15AD:07B0`) Paravirtualized 10GbE NIC driver.
//!
//! Implements the official VMware VMXNET3 Rev 1 / UPT Rev 1 hardware interface:
//! - BAR0 (PT / Pass-Through registers): `TXPROD` (`0x600`), `RXPROD` (`0x800`), `RXPROD2` (`0xA00`)
//! - BAR1 (VD / Virtual Device registers): `VRRS`, `UVRS`, `DSAL`/`DSAH`, `CMD`, `MACL`/`MACH`
//! - Exact binary-compatible `Vmxnet3DriverShared`, `Vmxnet3TxQueueDesc` (256B), and
//!   `Vmxnet3RxQueueDesc` (256B) DMA structures
//! - Generation-bit synchronized 32-entry TX cmd/comp and RX cmd/comp rings

use alloc::string::ToString;
use core::mem::size_of;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use astralis_abi::{HalError, NetDeviceInfo, NetworkDevice};
use drivers_platform::pci::{PciBarKind, PciDevice};
use kernel_mm::frame::{alloc_contiguous, free_contiguous, PAGE_SIZE};

/// VMware PCI Vendor / Device IDs for VMXNET3.
pub const VMWARE_VENDOR_ID: u16 = 0x15AD;
pub const VMXNET3_DEVICE_ID: u16 = 0x07B0;

/// Descriptor ring size (VMXNET3 requires multiples of 32).
pub const RING_SIZE: usize = 32;
/// Buffer size per packet descriptor (2 KiB).
pub const DMA_BUF_SIZE: usize = 2048;
/// Pages required for 32 x 2 KiB buffers (16 pages = 64 KiB).
const BUF_RING_PAGES: usize = (RING_SIZE * DMA_BUF_SIZE) / PAGE_SIZE;

// BAR0 (PT - Pass-Through) register offsets
pub const PT_REG_IMR: u32 = 0x000;
pub const PT_REG_TXPROD: u32 = 0x600;
pub const PT_REG_RXPROD: u32 = 0x800;
pub const PT_REG_RXPROD2: u32 = 0xA00;

// BAR1 (VD - Virtual Device) register offsets
pub const VD_REG_VRRS: u32 = 0x000;
pub const VD_REG_UVRS: u32 = 0x008;
pub const VD_REG_DSAL: u32 = 0x010;
pub const VD_REG_DSAH: u32 = 0x018;
pub const VD_REG_CMD: u32 = 0x020;
pub const VD_REG_MACL: u32 = 0x028;
pub const VD_REG_MACH: u32 = 0x030;
pub const VD_REG_ICR: u32 = 0x038;
pub const VD_REG_ECR: u32 = 0x040;

// VD Commands
pub const CMD_ACTIVATE_DEV: u32 = 0xCAFE_0000;
pub const CMD_QUIESCE_DEV: u32 = 0xCAFE_0001;
pub const CMD_RESET_DEV: u32 = 0xCAFE_0002;
pub const CMD_UPDATE_RX_MODE: u32 = 0xCAFE_0003;
pub const CMD_GET_STATUS: u32 = 0xF00D_0000;
pub const CMD_GET_STATS: u32 = 0xF00D_0001;
pub const CMD_GET_LINK: u32 = 0xF00D_0002;
pub const CMD_GET_MACL: u32 = 0xF00D_0003;
pub const CMD_GET_MACH: u32 = 0xF00D_0004;

/// `Vmxnet3DriverShared.magic` signature.
pub const VMXNET3_REV1_MAGIC: u32 = 0xBABE_FEE1;
/// Initial generation bit (1 per VMXNET3 specification).
pub const VMXNET3_INIT_GEN: u32 = 1;

/// RX filter mode flags.
pub const RXM_UCAST: u32 = 0x01;
pub const RXM_MCAST: u32 = 0x02;
pub const RXM_BCAST: u32 = 0x04;
pub const RXM_ALL_MULTI: u32 = 0x08;

/// IntrCtrl disable-all bit.
pub const INTRCTRL_DISABLE_ALL: u32 = 0x01;

// Offsets inside `shared_page` (4 KiB):
const OFFSET_TX_QDESC: usize = 0x400; // 1024 (128-byte aligned)
const OFFSET_RX_QDESC: usize = 0x500; // 1280 (128-byte aligned)

// Offsets inside `tx_rings_page` (4 KiB, 512-byte aligned):
const OFFSET_TX_CMD_RING: usize = 0x000;
const OFFSET_TX_COMP_RING: usize = 0x200;

// Offsets inside `rx_rings_page` (4 KiB, 512-byte aligned):
const OFFSET_RX_CMD0_RING: usize = 0x000;
const OFFSET_RX_CMD1_RING: usize = 0x200;
const OFFSET_RX_COMP_RING: usize = 0x400;

/// Guest driver identification metadata inside [`Vmxnet3MiscConf`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3DriverInfo {
    pub version: u32,
    /// Guest OS bits: `bits[1:0] = 2` (64-bit), `bits[5:2] = 1` (Linux/Other).
    pub gos: u32,
    pub vmxnet3_rev_spt: u32,
    pub upt_ver_spt: u32,
}

/// Miscellaneous device configuration inside [`Vmxnet3DsDevRead`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3MiscConf {
    pub driver_info: Vmxnet3DriverInfo,
    pub upt_features: u64,
    pub dd_pa: u64,
    pub queue_desc_pa: u64,
    pub dd_len: u32,
    pub queue_desc_len: u32,
    pub mtu: u32,
    pub max_num_rx_sg: u16,
    pub num_tx_queues: u8,
    pub num_rx_queues: u8,
    pub reserved: [u32; 4],
}

/// Interrupt configuration block inside [`Vmxnet3DsDevRead`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Vmxnet3IntrConf {
    pub auto_mask: u8,
    pub num_intrs: u8,
    pub event_intr_idx: u8,
    pub mod_levels: [u8; 25],
    pub intr_ctrl: u32,
    pub reserved: [u32; 2],
}

impl Default for Vmxnet3IntrConf {
    fn default() -> Self {
        Self {
            auto_mask: 0,
            num_intrs: 1,
            event_intr_idx: 0,
            mod_levels: [0; 25],
            intr_ctrl: INTRCTRL_DISABLE_ALL,
            reserved: [0; 2],
        }
    }
}

/// RX filter and VLAN bitmap configuration inside [`Vmxnet3DsDevRead`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Vmxnet3RxFilterConf {
    pub rx_mode: u32,
    pub mf_table_len: u16,
    pub mf_table_pad: u16,
    pub mf_table_pa: u64,
    pub vf_table: [u32; 128],
}

impl Default for Vmxnet3RxFilterConf {
    fn default() -> Self {
        Self {
            rx_mode: RXM_UCAST | RXM_BCAST | RXM_ALL_MULTI,
            mf_table_len: 0,
            mf_table_pad: 0,
            mf_table_pa: 0,
            vf_table: [0; 128],
        }
    }
}

/// Variable-length configuration descriptor (RSS / PM / Plugin).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3VarLenConfDesc {
    pub conf_ver: u32,
    pub conf_len: u32,
    pub conf_pa: u64,
}

/// Device-readable portion of [`Vmxnet3DriverShared`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3DsDevRead {
    pub misc: Vmxnet3MiscConf,
    pub intr_conf: Vmxnet3IntrConf,
    pub rx_filter_conf: Vmxnet3RxFilterConf,
    pub rss_conf: Vmxnet3VarLenConfDesc,
    pub pm_conf: Vmxnet3VarLenConfDesc,
    pub plugin_conf: Vmxnet3VarLenConfDesc,
}

/// Top-level VMXNET3 Driver Shared Area (`DSAL`/`DSAH`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3DriverShared {
    pub magic: u32,
    pub pad1: u32,
    pub dev_read: Vmxnet3DsDevRead,
    pub ecr: u32,
    pub pad2: u32,
}

/// TX Queue Control (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3TxQueueCtrl {
    pub tx_num_deferred: u32,
    pub tx_threshold: u32,
    pub reserved: u64,
}

/// TX Queue Configuration (64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3TxQueueConf {
    pub tx_ring_base_pa: u64,
    pub data_ring_base_pa: u64,
    pub comp_ring_base_pa: u64,
    pub dd_pa: u64,
    pub reserved: u64,
    pub tx_ring_size: u32,
    pub data_ring_size: u32,
    pub comp_ring_size: u32,
    pub dd_len: u32,
    pub intr_idx: u8,
    pub pad: [u8; 7],
}

/// Queue runtime status (8 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3QueueStatus {
    pub stopped: u8,
    pub pad: [u8; 3],
    pub error: u32,
}

/// Complete 256-byte VMXNET3 TX Queue Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Vmxnet3TxQueueDesc {
    pub ctrl: Vmxnet3TxQueueCtrl,
    pub conf: Vmxnet3TxQueueConf,
    pub status: Vmxnet3QueueStatus,
    pub stats: [u64; 10],
    pub pad: [u8; 88],
}

impl Default for Vmxnet3TxQueueDesc {
    fn default() -> Self {
        Self {
            ctrl: Vmxnet3TxQueueCtrl::default(),
            conf: Vmxnet3TxQueueConf::default(),
            status: Vmxnet3QueueStatus::default(),
            stats: [0; 10],
            pad: [0; 88],
        }
    }
}

/// RX Queue Control (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3RxQueueCtrl {
    pub update_rx_prod: u8,
    pub pad: [u8; 7],
    pub reserved: u64,
}

/// RX Queue Configuration (64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3RxQueueConf {
    pub rx_ring_base_pa: [u64; 2],
    pub comp_ring_base_pa: u64,
    pub dd_pa: u64,
    pub rx_data_ring_base_pa: u64,
    pub rx_ring_size: [u32; 2],
    pub comp_ring_size: u32,
    pub dd_len: u32,
    pub intr_idx: u8,
    pub pad1: u8,
    pub rx_data_ring_desc_size: u16,
    pub pad2: [u8; 4],
}

/// Complete 256-byte VMXNET3 RX Queue Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Vmxnet3RxQueueDesc {
    pub ctrl: Vmxnet3RxQueueCtrl,
    pub conf: Vmxnet3RxQueueConf,
    pub status: Vmxnet3QueueStatus,
    pub stats: [u64; 10],
    pub pad: [u8; 88],
}

impl Default for Vmxnet3RxQueueDesc {
    fn default() -> Self {
        Self {
            ctrl: Vmxnet3RxQueueCtrl::default(),
            conf: Vmxnet3RxQueueConf::default(),
            status: Vmxnet3QueueStatus::default(),
            stats: [0; 10],
            pad: [0; 88],
        }
    }
}

/// 16-byte VMXNET3 TX Command Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3TxDesc {
    pub addr: u64,
    /// `len[13:0] | gen[14] | ...`
    pub dword2: u32,
    /// `eop[12] | cq[13] | ...`
    pub dword3: u32,
}

/// 16-byte VMXNET3 TX Completion Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3TxCompDesc {
    /// `txd_idx[11:0]`
    pub dword0: u32,
    pub dword1: u32,
    pub dword2: u32,
    /// `gen[31]`
    pub dword3: u32,
}

/// 16-byte VMXNET3 RX Command Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3RxDesc {
    pub addr: u64,
    /// `len[13:0] | btype[14] | gen[31]`
    pub dword2: u32,
    pub dword3: u32,
}

/// 16-byte VMXNET3 RX Completion Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vmxnet3RxCompDesc {
    /// `rxd_idx[11:0] | eop[14] | sop[15] | rq_id[25:16]`
    pub dword0: u32,
    pub dword1: u32,
    /// `len[13:0] | err[14]`
    pub dword2: u32,
    /// `gen[31]`
    pub dword3: u32,
}

// Compile-time ABI layout verification against the VMware VMXNET3 Rev 1 spec!
const _: () = {
    assert!(size_of::<Vmxnet3DriverInfo>() == 16);
    assert!(size_of::<Vmxnet3MiscConf>() == 72);
    assert!(size_of::<Vmxnet3IntrConf>() == 40);
    assert!(size_of::<Vmxnet3RxFilterConf>() == 528);
    assert!(size_of::<Vmxnet3DriverShared>() == 704);
    assert!(size_of::<Vmxnet3TxQueueDesc>() == 256);
    assert!(size_of::<Vmxnet3RxQueueDesc>() == 256);
    assert!(size_of::<Vmxnet3TxDesc>() == 16);
    assert!(size_of::<Vmxnet3TxCompDesc>() == 16);
    assert!(size_of::<Vmxnet3RxDesc>() == 16);
    assert!(size_of::<Vmxnet3RxCompDesc>() == 16);
};

/// Returns `true` if `(vendor_id, device_id)` is a VMware VMXNET3 controller (`15AD:07B0`).
pub const fn is_supported_pci(vendor_id: u16, device_id: u16) -> bool {
    vendor_id == VMWARE_VENDOR_ID && device_id == VMXNET3_DEVICE_ID
}

/// Decodes the return value of `CMD_GET_LINK` (`(speed_mbps << 16) | link_up`).
pub const fn decode_link_word(word: u32) -> (bool, u32) {
    let up = (word & 1) != 0;
    if !up {
        (false, 0)
    } else {
        (true, word >> 16)
    }
}

/// Native VMware VMXNET3 Paravirtualized Network Interface Driver.
pub struct Vmxnet3Driver {
    pt_base: u64,
    vd_base: u64,
    hhdm_offset: u64,
    mac: [u8; 6],
    shared_phys: u64,
    tx_rings_phys: u64,
    rx_rings_phys: u64,
    tx_bufs_phys: u64,
    rx_bufs_phys: u64,
    tx_prod: usize,
    tx_gen: u32,
    tx_comp_idx: usize,
    tx_comp_gen: u32,
    tx_inflight: usize,
    rx_next_fill: usize,
    rx_fill_gen: u32,
    rx_comp_idx: usize,
    rx_comp_gen: u32,
    tx_packets: u64,
    rx_packets: u64,
    owns_dma: bool,
}

// Safety: `Vmxnet3Driver` owns exclusive access to its BAR0/BAR1 MMIO and DMA structures.
unsafe impl Send for Vmxnet3Driver {}

impl Vmxnet3Driver {
    /// Probes and initializes a VMware VMXNET3 controller from a discovered [`PciDevice`].
    pub fn probe_pci(pci: &PciDevice) -> Result<Self, HalError> {
        if !is_supported_pci(pci.vendor_id, pci.device_id) {
            return Err(HalError::NoDevice);
        }

        pci.enable_bus_mastering();
        pci.set_intx_disabled(true);

        let bar0 = pci
            .bar_address_and_size(0)
            .or_else(|| pci.bar_address(0))
            .ok_or(HalError::IoError)?;
        let bar1 = pci
            .bar_address_and_size(1)
            .or_else(|| pci.bar_address(1))
            .ok_or(HalError::IoError)?;

        if bar0.kind != PciBarKind::Memory
            || bar1.kind != PciBarKind::Memory
            || bar0.address == 0
            || bar1.address == 0
        {
            return Err(HalError::IoError);
        }

        let hhdm = if pci.hhdm_offset != 0 {
            pci.hhdm_offset
        } else {
            kernel_mm::hhdm_offset()
        };
        let pt_base = kernel_mm::map_mmio(bar0.address, (bar0.size as usize).max(4096))
            .unwrap_or_else(|_| hhdm.wrapping_add(bar0.address));
        let vd_base = kernel_mm::map_mmio(bar1.address, (bar1.size as usize).max(4096))
            .unwrap_or_else(|_| hhdm.wrapping_add(bar1.address));

        let shared_phys = alloc_contiguous(1, 1).ok_or(HalError::IoError)?;
        let tx_rings_phys = match alloc_contiguous(1, 1) {
            Some(p) => p,
            None => {
                free_contiguous(shared_phys, 1);
                return Err(HalError::IoError);
            }
        };
        let rx_rings_phys = match alloc_contiguous(1, 1) {
            Some(p) => p,
            None => {
                free_contiguous(shared_phys, 1);
                free_contiguous(tx_rings_phys, 1);
                return Err(HalError::IoError);
            }
        };
        let tx_bufs_phys = match alloc_contiguous(BUF_RING_PAGES, 1) {
            Some(p) => p,
            None => {
                free_contiguous(shared_phys, 1);
                free_contiguous(tx_rings_phys, 1);
                free_contiguous(rx_rings_phys, 1);
                return Err(HalError::IoError);
            }
        };
        let rx_bufs_phys = match alloc_contiguous(BUF_RING_PAGES, 1) {
            Some(p) => p,
            None => {
                free_contiguous(shared_phys, 1);
                free_contiguous(tx_rings_phys, 1);
                free_contiguous(rx_rings_phys, 1);
                free_contiguous(tx_bufs_phys, BUF_RING_PAGES);
                return Err(HalError::IoError);
            }
        };

        let res = unsafe {
            Self::init_with_regions(
                pt_base,
                vd_base,
                hhdm,
                shared_phys,
                tx_rings_phys,
                rx_rings_phys,
                tx_bufs_phys,
                rx_bufs_phys,
                true,
            )
        };
        if res.is_err() {
            free_contiguous(shared_phys, 1);
            free_contiguous(tx_rings_phys, 1);
            free_contiguous(rx_rings_phys, 1);
            free_contiguous(tx_bufs_phys, BUF_RING_PAGES);
            free_contiguous(rx_bufs_phys, BUF_RING_PAGES);
        }
        res
    }

    /// Low-level initializer operating over pre-allocated BAR0 PT, BAR1 VD, and DMA memory.
    ///
    /// # Safety
    /// - `pt_base` and `vd_base` must point to valid 4 KiB VMXNET3 BAR0/BAR1 register regions.
    /// - DMA physical buffers must be valid and writable via `hhdm_offset + phys`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn init_with_regions(
        pt_base: u64,
        vd_base: u64,
        hhdm_offset: u64,
        shared_phys: u64,
        tx_rings_phys: u64,
        rx_rings_phys: u64,
        tx_bufs_phys: u64,
        rx_bufs_phys: u64,
        owns_dma: bool,
    ) -> Result<Self, HalError> {
        let mut drv = Self {
            pt_base,
            vd_base,
            hhdm_offset,
            mac: [0; 6],
            shared_phys,
            tx_rings_phys,
            rx_rings_phys,
            tx_bufs_phys,
            rx_bufs_phys,
            tx_prod: 0,
            tx_gen: VMXNET3_INIT_GEN,
            tx_comp_idx: 0,
            tx_comp_gen: VMXNET3_INIT_GEN,
            tx_inflight: 0,
            rx_next_fill: 0,
            rx_fill_gen: VMXNET3_INIT_GEN,
            rx_comp_idx: 0,
            rx_comp_gen: VMXNET3_INIT_GEN,
            tx_packets: 0,
            rx_packets: 0,
            owns_dma,
        };

        // 1. VMXNET3 Rev 1 & UPT Rev 1 version handshake.
        let vrrs = drv.vd_read(VD_REG_VRRS);
        if (vrrs & 1) == 0 {
            return Err(HalError::NotSupported);
        }
        drv.vd_write(VD_REG_VRRS, 1);

        let uvrs = drv.vd_read(VD_REG_UVRS);
        if (uvrs & 1) == 0 {
            return Err(HalError::NotSupported);
        }
        drv.vd_write(VD_REG_UVRS, 1);

        // 2. Reset controller and read burned-in MAC via CMD_GET_MACL / CMD_GET_MACH.
        drv.vd_write(VD_REG_CMD, CMD_RESET_DEV);
        let mac_lo = drv.vd_cmd_read(CMD_GET_MACL);
        let mac_hi = drv.vd_cmd_read(CMD_GET_MACH);
        drv.mac = [
            (mac_lo & 0xFF) as u8,
            ((mac_lo >> 8) & 0xFF) as u8,
            ((mac_lo >> 16) & 0xFF) as u8,
            ((mac_lo >> 24) & 0xFF) as u8,
            (mac_hi & 0xFF) as u8,
            ((mac_hi >> 8) & 0xFF) as u8,
        ];
        drv.vd_write(VD_REG_MACL, mac_lo);
        drv.vd_write(VD_REG_MACH, mac_hi & 0xFFFF);

        // 3. Zero and populate DriverShared, TxQueueDesc, and RxQueueDesc in DMA RAM.
        let shared_virt = hhdm_offset.wrapping_add(shared_phys) as *mut u8;
        core::ptr::write_bytes(shared_virt, 0, PAGE_SIZE);
        core::ptr::write_bytes(hhdm_offset.wrapping_add(tx_rings_phys) as *mut u8, 0, PAGE_SIZE);
        core::ptr::write_bytes(hhdm_offset.wrapping_add(rx_rings_phys) as *mut u8, 0, PAGE_SIZE);

        let tx_qdesc_pa = shared_phys + OFFSET_TX_QDESC as u64;
        let rx_qdesc_pa = shared_phys + OFFSET_RX_QDESC as u64;
        let _ = rx_qdesc_pa; // Immediately follows tx_qdesc_pa (total queue_desc_len = 512).

        let mut shared = Vmxnet3DriverShared::default();
        shared.magic = VMXNET3_REV1_MAGIC;
        shared.dev_read.misc.driver_info = Vmxnet3DriverInfo {
            version: 0x0001_0000,
            gos: (2 << 0) | (1 << 2), // 64-bit guest OS
            vmxnet3_rev_spt: 1,
            upt_ver_spt: 1,
        };
        shared.dev_read.misc.upt_features = 0;
        shared.dev_read.misc.queue_desc_pa = tx_qdesc_pa;
        shared.dev_read.misc.queue_desc_len =
            (size_of::<Vmxnet3TxQueueDesc>() + size_of::<Vmxnet3RxQueueDesc>()) as u32;
        shared.dev_read.misc.mtu = 1500;
        shared.dev_read.misc.max_num_rx_sg = 0;
        shared.dev_read.misc.num_tx_queues = 1;
        shared.dev_read.misc.num_rx_queues = 1;
        shared.dev_read.intr_conf = Vmxnet3IntrConf::default();
        shared.dev_read.rx_filter_conf = Vmxnet3RxFilterConf::default();
        write_volatile(shared_virt as *mut Vmxnet3DriverShared, shared);

        let mut tx_qd = Vmxnet3TxQueueDesc::default();
        tx_qd.ctrl.tx_threshold = 1;
        tx_qd.conf.tx_ring_base_pa = tx_rings_phys + OFFSET_TX_CMD_RING as u64;
        tx_qd.conf.comp_ring_base_pa = tx_rings_phys + OFFSET_TX_COMP_RING as u64;
        tx_qd.conf.tx_ring_size = RING_SIZE as u32;
        tx_qd.conf.comp_ring_size = RING_SIZE as u32;
        tx_qd.conf.intr_idx = 0;
        write_volatile(
            shared_virt.add(OFFSET_TX_QDESC) as *mut Vmxnet3TxQueueDesc,
            tx_qd,
        );

        let mut rx_qd = Vmxnet3RxQueueDesc::default();
        rx_qd.conf.rx_ring_base_pa = [
            rx_rings_phys + OFFSET_RX_CMD0_RING as u64,
            rx_rings_phys + OFFSET_RX_CMD1_RING as u64,
        ];
        rx_qd.conf.comp_ring_base_pa = rx_rings_phys + OFFSET_RX_COMP_RING as u64;
        rx_qd.conf.rx_ring_size = [RING_SIZE as u32, RING_SIZE as u32];
        rx_qd.conf.comp_ring_size = RING_SIZE as u32;
        rx_qd.conf.intr_idx = 0;
        write_volatile(
            shared_virt.add(OFFSET_RX_QDESC) as *mut Vmxnet3RxQueueDesc,
            rx_qd,
        );

        // 4. Arm RX Ring 0 with 31 initial buffers (leaving 1 sentinel slot) and Ring 1 with body descriptors.
        let rx_ring0 = drv.rx_cmd0_ptr();
        let rx_ring1 = drv.rx_cmd1_ptr();
        for i in 0..(RING_SIZE - 1) {
            let buf_pa = drv.rx_buf_phys(i);
            let rxd0 = Vmxnet3RxDesc {
                addr: buf_pa,
                dword2: (DMA_BUF_SIZE as u32) | (VMXNET3_INIT_GEN << 31),
                dword3: 0,
            };
            write_volatile(rx_ring0.add(i), rxd0);
            let rxd1 = Vmxnet3RxDesc {
                addr: buf_pa,
                dword2: (DMA_BUF_SIZE as u32) | (1 << 14) | (VMXNET3_INIT_GEN << 31),
                dword3: 0,
            };
            write_volatile(rx_ring1.add(i), rxd1);
        }
        drv.rx_next_fill = RING_SIZE - 1;
        drv.rx_fill_gen = VMXNET3_INIT_GEN;
        fence(Ordering::SeqCst);

        // 5. Register DriverShared physical address and activate device.
        drv.vd_write(VD_REG_DSAL, shared_phys as u32);
        drv.vd_write(VD_REG_DSAH, (shared_phys >> 32) as u32);
        let act_status = drv.vd_cmd_read(CMD_ACTIVATE_DEV);
        if act_status != 0 {
            return Err(HalError::IoError);
        }

        // Mask interrupt vector 0 (polling mode) and ring RXPROD doorbells.
        drv.pt_write(PT_REG_IMR, 1);
        drv.pt_write(PT_REG_RXPROD, drv.rx_next_fill as u32);
        drv.pt_write(PT_REG_RXPROD2, drv.rx_next_fill as u32);

        Ok(drv)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn init_for_test_active(
        pt_base: u64,
        vd_base: u64,
        hhdm_offset: u64,
        mac: [u8; 6],
        shared_phys: u64,
        tx_rings_phys: u64,
        rx_rings_phys: u64,
        tx_bufs_phys: u64,
        rx_bufs_phys: u64,
    ) -> Self {
        let drv = Self {
            pt_base,
            vd_base,
            hhdm_offset,
            mac,
            shared_phys,
            tx_rings_phys,
            rx_rings_phys,
            tx_bufs_phys,
            rx_bufs_phys,
            tx_prod: 0,
            tx_gen: VMXNET3_INIT_GEN,
            tx_comp_idx: 0,
            tx_comp_gen: VMXNET3_INIT_GEN,
            tx_inflight: 0,
            rx_next_fill: RING_SIZE - 1,
            rx_fill_gen: VMXNET3_INIT_GEN,
            rx_comp_idx: 0,
            rx_comp_gen: VMXNET3_INIT_GEN,
            tx_packets: 0,
            rx_packets: 0,
            owns_dma: false,
        };
        core::ptr::write_bytes(hhdm_offset.wrapping_add(tx_rings_phys) as *mut u8, 0, PAGE_SIZE);
        core::ptr::write_bytes(hhdm_offset.wrapping_add(rx_rings_phys) as *mut u8, 0, PAGE_SIZE);
        let rx_ring0 = drv.rx_cmd0_ptr();
        for i in 0..(RING_SIZE - 1) {
            write_volatile(
                rx_ring0.add(i),
                Vmxnet3RxDesc {
                    addr: drv.rx_buf_phys(i),
                    dword2: (DMA_BUF_SIZE as u32) | (VMXNET3_INIT_GEN << 31),
                    dword3: 0,
                },
            );
        }
        drv.pt_write(PT_REG_RXPROD, drv.rx_next_fill as u32);
        drv
    }

    #[inline]
    fn pt_write(&self, offset: u32, val: u32) {
        unsafe { write_volatile(self.pt_base.wrapping_add(offset as u64) as *mut u32, val) };
    }

    #[inline]
    fn vd_read(&self, offset: u32) -> u32 {
        unsafe { read_volatile(self.vd_base.wrapping_add(offset as u64) as *const u32) }
    }

    #[inline]
    fn vd_write(&self, offset: u32, val: u32) {
        unsafe { write_volatile(self.vd_base.wrapping_add(offset as u64) as *mut u32, val) };
    }

    #[inline]
    fn vd_cmd_read(&self, cmd: u32) -> u32 {
        self.vd_write(VD_REG_CMD, cmd);
        self.vd_read(VD_REG_CMD)
    }

    #[inline]
    fn tx_cmd_ptr(&self) -> *mut Vmxnet3TxDesc {
        self.hhdm_offset
            .wrapping_add(self.tx_rings_phys + OFFSET_TX_CMD_RING as u64) as *mut Vmxnet3TxDesc
    }

    #[inline]
    fn tx_comp_ptr(&self) -> *mut Vmxnet3TxCompDesc {
        self.hhdm_offset
            .wrapping_add(self.tx_rings_phys + OFFSET_TX_COMP_RING as u64)
            as *mut Vmxnet3TxCompDesc
    }

    #[inline]
    fn rx_cmd0_ptr(&self) -> *mut Vmxnet3RxDesc {
        self.hhdm_offset
            .wrapping_add(self.rx_rings_phys + OFFSET_RX_CMD0_RING as u64) as *mut Vmxnet3RxDesc
    }

    #[inline]
    fn rx_cmd1_ptr(&self) -> *mut Vmxnet3RxDesc {
        self.hhdm_offset
            .wrapping_add(self.rx_rings_phys + OFFSET_RX_CMD1_RING as u64) as *mut Vmxnet3RxDesc
    }

    #[inline]
    fn rx_comp_ptr(&self) -> *mut Vmxnet3RxCompDesc {
        self.hhdm_offset
            .wrapping_add(self.rx_rings_phys + OFFSET_RX_COMP_RING as u64)
            as *mut Vmxnet3RxCompDesc
    }

    #[inline]
    fn tx_buf_phys(&self, idx: usize) -> u64 {
        self.tx_bufs_phys + (idx * DMA_BUF_SIZE) as u64
    }

    #[inline]
    fn rx_buf_phys(&self, idx: usize) -> u64 {
        self.rx_bufs_phys + (idx * DMA_BUF_SIZE) as u64
    }

    #[inline]
    fn tx_buf_virt(&self, idx: usize) -> *mut u8 {
        self.hhdm_offset.wrapping_add(self.tx_buf_phys(idx)) as *mut u8
    }

    #[inline]
    fn rx_buf_virt(&self, idx: usize) -> *mut u8 {
        self.hhdm_offset.wrapping_add(self.rx_buf_phys(idx)) as *mut u8
    }

    /// Reclaims completed TX descriptors from the TX completion ring.
    fn drain_tx_completions(&mut self) {
        fence(Ordering::Acquire);
        let comp_ring = self.tx_comp_ptr();
        for _ in 0..RING_SIZE {
            let comp = unsafe { read_volatile(comp_ring.add(self.tx_comp_idx)) };
            if (comp.dword3 >> 31) != self.tx_comp_gen {
                break;
            }
            self.tx_inflight = self.tx_inflight.saturating_sub(1);
            self.tx_comp_idx += 1;
            if self.tx_comp_idx == RING_SIZE {
                self.tx_comp_idx = 0;
                self.tx_comp_gen ^= 1;
            }
        }
    }

    /// Queries real link status and speed (Mbps) via `CMD_GET_LINK`.
    pub fn link_status_and_speed(&self) -> (bool, u32) {
        decode_link_word(self.vd_cmd_read(CMD_GET_LINK))
    }
}

impl NetworkDevice for Vmxnet3Driver {
    fn info(&self) -> NetDeviceInfo {
        let (link_up, speed_mbps) = self.link_status_and_speed();
        NetDeviceInfo {
            name: "VMware VMXNET3 10GbE Paravirtual NIC".to_string(),
            driver_name: "vmxnet3".to_string(),
            vendor_id: VMWARE_VENDOR_ID,
            device_id: VMXNET3_DEVICE_ID,
            mac: self.mac,
            link_up,
            speed_mbps,
            ipv4_addr: None,
            subnet_mask: None,
            gateway: None,
            dns_server: None,
            tx_packets: self.tx_packets,
            rx_packets: self.rx_packets,
        }
    }

    fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    fn link_up(&self) -> bool {
        self.link_status_and_speed().0
    }

    fn send_frame(&mut self, frame: &[u8]) -> Result<(), HalError> {
        if frame.is_empty() || frame.len() > DMA_BUF_SIZE {
            return Err(HalError::InvalidParam);
        }

        self.drain_tx_completions();
        if self.tx_inflight >= RING_SIZE - 1 {
            return Err(HalError::Busy);
        }

        let idx = self.tx_prod;
        let send_len = frame.len().max(60);
        let buf_ptr = self.tx_buf_virt(idx);
        let desc_ptr = unsafe { self.tx_cmd_ptr().add(idx) };

        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf_ptr, frame.len());
            if send_len > frame.len() {
                core::ptr::write_bytes(buf_ptr.add(frame.len()), 0, send_len - frame.len());
            }
            let txd = Vmxnet3TxDesc {
                addr: self.tx_buf_phys(idx),
                dword2: ((send_len as u32) & 0x3FFF) | (self.tx_gen << 14),
                dword3: (1 << 12) | (1 << 13), // EOP | CQ
            };
            write_volatile(desc_ptr, txd);
        }
        fence(Ordering::SeqCst);

        self.tx_prod += 1;
        if self.tx_prod == RING_SIZE {
            self.tx_prod = 0;
            self.tx_gen ^= 1;
        }
        self.tx_inflight += 1;
        self.pt_write(PT_REG_TXPROD, self.tx_prod as u32);
        self.tx_packets = self.tx_packets.saturating_add(1);
        Ok(())
    }

    fn recv_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, HalError> {
        fence(Ordering::Acquire);
        let comp_ptr = unsafe { self.rx_comp_ptr().add(self.rx_comp_idx) };
        let comp = unsafe { read_volatile(comp_ptr) };

        if (comp.dword3 >> 31) != self.rx_comp_gen {
            return Ok(None);
        }

        let rxd_idx = (comp.dword0 & 0x0FFF) as usize;
        let frame_len = (comp.dword2 & 0x3FFF) as usize;
        let has_err = (comp.dword2 & (1 << 14)) != 0;

        if !has_err && frame_len > 0 && frame_len <= DMA_BUF_SIZE && buf.len() < frame_len {
            return Err(HalError::BufferTooSmall);
        }

        let result = if !has_err && frame_len > 0 && frame_len <= DMA_BUF_SIZE && rxd_idx < RING_SIZE
        {
            let src_ptr = self.rx_buf_virt(rxd_idx);
            unsafe {
                core::ptr::copy_nonoverlapping(src_ptr, buf.as_mut_ptr(), frame_len);
            }
            self.rx_packets = self.rx_packets.saturating_add(1);
            Ok(Some(frame_len))
        } else {
            Ok(None)
        };

        // Advance RX completion ring cursor.
        self.rx_comp_idx += 1;
        if self.rx_comp_idx == RING_SIZE {
            self.rx_comp_idx = 0;
            self.rx_comp_gen ^= 1;
        }

        // Refill the next RX command slot and ring RXPROD doorbell.
        let fill_idx = self.rx_next_fill;
        let rxd = Vmxnet3RxDesc {
            addr: self.rx_buf_phys(fill_idx),
            dword2: (DMA_BUF_SIZE as u32) | (self.rx_fill_gen << 31),
            dword3: 0,
        };
        unsafe {
            write_volatile(self.rx_cmd0_ptr().add(fill_idx), rxd);
        }
        fence(Ordering::SeqCst);

        self.rx_next_fill += 1;
        if self.rx_next_fill == RING_SIZE {
            self.rx_next_fill = 0;
            self.rx_fill_gen ^= 1;
        }
        self.pt_write(PT_REG_RXPROD, self.rx_next_fill as u32);

        result
    }
}

impl Drop for Vmxnet3Driver {
    fn drop(&mut self) {
        if self.owns_dma {
            self.vd_write(VD_REG_CMD, CMD_QUIESCE_DEV);
            self.vd_write(VD_REG_CMD, CMD_RESET_DEV);
            fence(Ordering::SeqCst);
            free_contiguous(self.shared_phys, 1);
            free_contiguous(self.tx_rings_phys, 1);
            free_contiguous(self.rx_rings_phys, 1);
            free_contiguous(self.tx_bufs_phys, BUF_RING_PAGES);
            free_contiguous(self.rx_bufs_phys, BUF_RING_PAGES);
        }
    }
}
