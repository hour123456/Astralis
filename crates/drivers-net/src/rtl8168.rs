//! Native Realtek RTL8168 / RTL8111 / RTL8136 / RTL8169 / RTL8125 (`0x10EC`) PCI/PCIe NIC driver.
//!
//! Ubiquitous on desktop/workstation motherboards (Intel H61/P67/Z67/B85 through modern AM5/LGA1700):
//! - `10EC:8168` — Realtek RTL8168 / RTL8111 PCIe Gigabit Ethernet
//! - `10EC:8136` — Realtek RTL810xE / RTL8136 PCIe Fast Ethernet
//! - `10EC:8169` — Realtek RTL8169 PCI Gigabit Ethernet
//! - `10EC:8125` — Realtek RTL8125 PCIe 2.5GbE Ethernet

use alloc::string::ToString;
use core::hint::spin_loop as cpu_pause;
use core::mem::size_of;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use astralis_abi::{HalError, NetDeviceInfo, NetworkDevice};
use drivers_platform::pci::{PciBarKind, PciDevice};
use kernel_mm::frame::{alloc_contiguous, free_contiguous, PAGE_SIZE};

/// Realtek PCI Vendor ID.
pub const REALTEK_VENDOR_ID: u16 = 0x10EC;

/// Supported Realtek RTL8168 / RTL8111 / RTL8136 / RTL8169 / RTL8125 PCI Device IDs.
pub const RTL8168_DEVICE_IDS: &[u16] = &[
    0x8168, // RTL8168 / RTL8111 PCIe GbE
    0x8136, // RTL810xE / RTL8136 PCIe Fast Ethernet
    0x8169, // RTL8169 PCI GbE
    0x8125, // RTL8125 PCIe 2.5GbE
];

/// Descriptor count per RX/TX ring.
pub const RING_SIZE: usize = 32;
/// Buffer size per descriptor (2 KiB).
pub const DMA_BUF_SIZE: usize = 2048;
/// Pages required for 32 x 2 KiB buffers (16 pages = 64 KiB).
const BUF_RING_PAGES: usize = (RING_SIZE * DMA_BUF_SIZE) / PAGE_SIZE;

// Realtek MMIO Register Offsets
pub const REG_IDR0: u32 = 0x00;
pub const REG_MAR0: u32 = 0x08;
pub const REG_MAR4: u32 = 0x0C;
pub const REG_TNPDS_LO: u32 = 0x20;
pub const REG_TNPDS_HI: u32 = 0x24;
pub const REG_THPDS_LO: u32 = 0x28;
pub const REG_THPDS_HI: u32 = 0x2C;
pub const REG_CMD: u32 = 0x37;
pub const REG_TPPOLL: u32 = 0x38;
pub const REG_IMR_16: u32 = 0x3C;
pub const REG_ISR_16: u32 = 0x3E;
pub const REG_IMR_8125: u32 = 0x38;
pub const REG_ISR_8125: u32 = 0x3C;
pub const REG_TCR: u32 = 0x40;
pub const REG_RCR: u32 = 0x44;
pub const REG_9346CR: u32 = 0x50;
pub const REG_PHYSTATUS: u32 = 0x6C;
pub const REG_TPPOLL_8125: u32 = 0x90;
pub const REG_RMS: u32 = 0xDA;
pub const REG_CPLUS_CMD: u32 = 0xE0;
pub const REG_RDSAR_LO: u32 = 0xE4;
pub const REG_RDSAR_HI: u32 = 0xE8;
pub const REG_MTPS: u32 = 0xEC;

// CMD register bits (0x37)
pub const CMD_TE: u8 = 1 << 2;
pub const CMD_RE: u8 = 1 << 3;
pub const CMD_RESET: u8 = 1 << 4;

// TPPOLL bits
pub const TPPOLL_NPQ: u8 = 1 << 6;
pub const TPPOLL_8125_NPQ: u8 = 1 << 0;

// 9346CR modes
pub const CFG9346_LOCK: u8 = 0x00;
pub const CFG9346_UNLOCK: u8 = 0xC0;

// TCR bits
pub const TCR_IFG_NORMAL: u32 = 3 << 24;
pub const TCR_MXDMA_UNLIMITED: u32 = 7 << 8;

// RCR bits
pub const RCR_AAP: u32 = 1 << 0;
pub const RCR_APM: u32 = 1 << 1; // Accept Physical Match
pub const RCR_AM: u32 = 1 << 2;  // Accept Multicast
pub const RCR_AB: u32 = 1 << 3;  // Accept Broadcast
pub const RCR_MXDMA_UNLIMITED: u32 = 7 << 8;
pub const RCR_RXFTH_NONE: u32 = 7 << 13;

// PHYSTATUS bits (0x6C)
pub const PHYSTAT_FULL_DUP: u8 = 1 << 0;
pub const PHYSTAT_LINK_STS: u8 = 1 << 1;
pub const PHYSTAT_10M: u8 = 1 << 2;
pub const PHYSTAT_100M: u8 = 1 << 3;
pub const PHYSTAT_1000M: u8 = 1 << 4;
pub const PHYSTAT_2500M_8125: u8 = 1 << 6;

// Descriptor `opts1` flags
pub const DESC_OWN: u32 = 1 << 31;
pub const DESC_EOR: u32 = 1 << 30;
pub const DESC_FS: u32 = 1 << 29;
pub const DESC_LS: u32 = 1 << 28;
pub const DESC_RX_RES: u32 = 1 << 21;
pub const DESC_LEN_MASK: u32 = 0x3FFF;

/// 16-byte Realtek RTL8168/8169/8125 RX & TX DMA Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RtlDesc {
    pub opts1: u32,
    pub opts2: u32,
    pub addr_lo: u32,
    pub addr_hi: u32,
}

const _: () = {
    assert!(size_of::<RtlDesc>() == 16);
    assert!(BUF_RING_PAGES == 16);
};

/// Returns `true` if `(vendor_id, device_id)` is a supported Realtek NIC.
pub fn is_supported_pci(vendor_id: u16, device_id: u16) -> bool {
    vendor_id == REALTEK_VENDOR_ID && RTL8168_DEVICE_IDS.contains(&device_id)
}

/// Human-readable Realtek NIC model name.
pub const fn model_name(device_id: u16) -> &'static str {
    match device_id {
        0x8168 => "Realtek RTL8168/8111 PCIe Gigabit Ethernet",
        0x8136 => "Realtek RTL810xE/8136 PCIe Fast Ethernet",
        0x8169 => "Realtek RTL8169 PCI Gigabit Ethernet",
        0x8125 => "Realtek RTL8125 PCIe 2.5GbE Ethernet",
        _ => "Realtek Gigabit Ethernet",
    }
}

/// Decodes Realtek `PHYSTATUS` (`0x6C`) into `(link_up, speed_mbps)`.
pub const fn decode_phystatus(device_id: u16, phystat: u8) -> (bool, u32) {
    let link_up = (phystat & PHYSTAT_LINK_STS) != 0;
    if !link_up {
        return (false, 0);
    }
    let speed = if device_id == 0x8125 && (phystat & PHYSTAT_2500M_8125) != 0 {
        2500
    } else if (phystat & PHYSTAT_1000M) != 0 {
        1000
    } else if (phystat & PHYSTAT_100M) != 0 {
        100
    } else if (phystat & PHYSTAT_10M) != 0 {
        10
    } else if device_id == 0x8136 {
        100
    } else {
        1000
    };
    (true, speed)
}

/// Native Realtek RTL8168 / RTL8111 / RTL8136 / RTL8169 / RTL8125 DMA driver.
pub struct Rtl8168Driver {
    mmio_base: u64,
    hhdm_offset: u64,
    vendor_id: u16,
    device_id: u16,
    mac: [u8; 6],
    rx_desc_phys: u64,
    tx_desc_phys: u64,
    rx_bufs_phys: u64,
    tx_bufs_phys: u64,
    rx_cur: usize,
    tx_cur: usize,
    tx_packets: u64,
    rx_packets: u64,
    owns_dma: bool,
}

// Safety: `Rtl8168Driver` holds exclusive ownership of its MMIO BAR and DMA rings.
unsafe impl Send for Rtl8168Driver {}

impl Rtl8168Driver {
    /// Probes and initializes a Realtek RTL8168/8111/8136/8169/8125 NIC from a [`PciDevice`].
    pub fn probe_pci(pci: &PciDevice) -> Result<Self, HalError> {
        if !is_supported_pci(pci.vendor_id, pci.device_id) {
            return Err(HalError::NoDevice);
        }

        pci.enable_bus_mastering();
        pci.set_intx_disabled(true);

        // RTL8168/8111/8136/8125 typically exposes MMIO on BAR2 (64-bit) or BAR1/BAR0.
        let mut mmio_bar = None;
        for bar_idx in [2u8, 1, 0, 3, 4] {
            if let Some(bar) = pci
                .bar_address_and_size(bar_idx)
                .or_else(|| pci.bar_address(bar_idx))
            {
                if bar.kind == PciBarKind::Memory && bar.address != 0 {
                    mmio_bar = Some(bar);
                    break;
                }
            }
        }
        let bar = mmio_bar.ok_or(HalError::IoError)?;
        let bar_size = (bar.size as usize).max(4096);
        let hhdm = if pci.hhdm_offset != 0 {
            pci.hhdm_offset
        } else {
            kernel_mm::hhdm_offset()
        };
        let mmio_base = kernel_mm::map_mmio(bar.address, bar_size)
            .unwrap_or_else(|_| hhdm.wrapping_add(bar.address));

        let rx_desc_phys = alloc_contiguous(1, 1).ok_or(HalError::IoError)?;
        let tx_desc_phys = match alloc_contiguous(1, 1) {
            Some(p) => p,
            None => {
                free_contiguous(rx_desc_phys, 1);
                return Err(HalError::IoError);
            }
        };
        let rx_bufs_phys = match alloc_contiguous(BUF_RING_PAGES, 1) {
            Some(p) => p,
            None => {
                free_contiguous(rx_desc_phys, 1);
                free_contiguous(tx_desc_phys, 1);
                return Err(HalError::IoError);
            }
        };
        let tx_bufs_phys = match alloc_contiguous(BUF_RING_PAGES, 1) {
            Some(p) => p,
            None => {
                free_contiguous(rx_desc_phys, 1);
                free_contiguous(tx_desc_phys, 1);
                free_contiguous(rx_bufs_phys, BUF_RING_PAGES);
                return Err(HalError::IoError);
            }
        };

        let res = unsafe {
            Self::init_with_regions(
                mmio_base,
                hhdm,
                pci.vendor_id,
                pci.device_id,
                rx_desc_phys,
                tx_desc_phys,
                rx_bufs_phys,
                tx_bufs_phys,
                true,
            )
        };
        if res.is_err() {
            free_contiguous(rx_desc_phys, 1);
            free_contiguous(tx_desc_phys, 1);
            free_contiguous(rx_bufs_phys, BUF_RING_PAGES);
            free_contiguous(tx_bufs_phys, BUF_RING_PAGES);
        }
        res
    }

    /// Low-level initializer operating over pre-allocated MMIO and DMA memory.
    ///
    /// # Safety
    /// - `mmio_base` must point to at least 256 bytes of mapped Realtek MMIO register space.
    /// - DMA physical regions must be valid and writable via `hhdm_offset + phys`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn init_with_regions(
        mmio_base: u64,
        hhdm_offset: u64,
        vendor_id: u16,
        device_id: u16,
        rx_desc_phys: u64,
        tx_desc_phys: u64,
        rx_bufs_phys: u64,
        tx_bufs_phys: u64,
        owns_dma: bool,
    ) -> Result<Self, HalError> {
        let mut drv = Self {
            mmio_base,
            hhdm_offset,
            vendor_id,
            device_id,
            mac: [0; 6],
            rx_desc_phys,
            tx_desc_phys,
            rx_bufs_phys,
            tx_bufs_phys,
            rx_cur: 0,
            tx_cur: 0,
            tx_packets: 0,
            rx_packets: 0,
            owns_dma,
        };

        // 1. Mask interrupts and clear pending ISR.
        if drv.is_rtl8125() {
            drv.write_u32(REG_IMR_8125, 0);
            drv.write_u32(REG_ISR_8125, 0xFFFF_FFFF);
        } else {
            drv.write_u16(REG_IMR_16, 0);
            drv.write_u16(REG_ISR_16, 0xFFFF);
        }

        // 2. Software reset (CMD.RST = 0x10) and poll until cleared.
        drv.write_u8(REG_CMD, CMD_RESET);
        for _ in 0..100_000 {
            if (drv.read_u8(REG_CMD) & CMD_RESET) == 0 {
                break;
            }
            cpu_pause();
        }
        if (drv.read_u8(REG_CMD) & CMD_RESET) != 0 {
            return Err(HalError::Timeout);
        }

        // 3. Read burned-in MAC address from IDR0..IDR5 and initialize rings + registers.
        drv.finish_init_after_reset();
        Ok(drv)
    }

    /// Completes MAC read, ring descriptor setup, and RX/TX enablement after reset clears.
    unsafe fn finish_init_after_reset(&mut self) {
        // 3. Read burned-in MAC address from IDR0..IDR5.
        for i in 0..6u32 {
            self.mac[i as usize] = self.read_u8(REG_IDR0 + i);
        }

        // 4. Initialize 32-entry RX and TX descriptor rings with EOR marker on last slot.
        let rx_ring = self.rx_ring_ptr();
        for i in 0..RING_SIZE {
            let buf_pa = self.rx_buf_phys(i);
            let eor = if i == RING_SIZE - 1 { DESC_EOR } else { 0 };
            let desc = RtlDesc {
                opts1: DESC_OWN | eor | (DMA_BUF_SIZE as u32),
                opts2: 0,
                addr_lo: buf_pa as u32,
                addr_hi: (buf_pa >> 32) as u32,
            };
            write_volatile(rx_ring.add(i), desc);
        }

        let tx_ring = self.tx_ring_ptr();
        for i in 0..RING_SIZE {
            let buf_pa = self.tx_buf_phys(i);
            let eor = if i == RING_SIZE - 1 { DESC_EOR } else { 0 };
            let desc = RtlDesc {
                opts1: eor, // Host owns initially (OWN = 0)
                opts2: 0,
                addr_lo: buf_pa as u32,
                addr_hi: (buf_pa >> 32) as u32,
            };
            write_volatile(tx_ring.add(i), desc);
        }
        fence(Ordering::SeqCst);

        // 5. Unlock config registers via 9346CR and program DMA bases & limits.
        self.write_u8(REG_9346CR, CFG9346_UNLOCK);
        self.write_u16(REG_RMS, DMA_BUF_SIZE as u16);
        self.write_u8(REG_MTPS, 0x3B); // Max TX packet size (59 * 128B)
        self.write_u16(REG_CPLUS_CMD, 0x0000);

        // Program 64-bit RX & TX descriptor ring base addresses (256-byte aligned).
        self.write_u32(REG_RDSAR_LO, self.rx_desc_phys as u32);
        self.write_u32(REG_RDSAR_HI, (self.rx_desc_phys >> 32) as u32);
        self.write_u32(REG_TNPDS_LO, self.tx_desc_phys as u32);
        self.write_u32(REG_TNPDS_HI, (self.tx_desc_phys >> 32) as u32);
        self.write_u32(REG_THPDS_LO, 0);
        self.write_u32(REG_THPDS_HI, 0);

        // Accept all multicast hash bins for IPv4/ARP compatibility (filtered by stack).
        self.write_u32(REG_MAR0, 0xFFFF_FFFF);
        self.write_u32(REG_MAR4, 0xFFFF_FFFF);

        // Enable RX & TX engines, then apply TCR and RCR per Realtek programming guide.
        self.write_u8(REG_CMD, CMD_RE | CMD_TE);
        self.write_u32(REG_TCR, TCR_IFG_NORMAL | TCR_MXDMA_UNLIMITED);
        self.write_u32(
            REG_RCR,
            RCR_APM | RCR_AM | RCR_AB | RCR_MXDMA_UNLIMITED | RCR_RXFTH_NONE,
        );

        // Re-lock config registers.
        self.write_u8(REG_9346CR, CFG9346_LOCK);
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn init_for_test_post_reset(
        mmio_base: u64,
        hhdm_offset: u64,
        vendor_id: u16,
        device_id: u16,
        rx_desc_phys: u64,
        tx_desc_phys: u64,
        rx_bufs_phys: u64,
        tx_bufs_phys: u64,
    ) -> Self {
        let mut drv = Self {
            mmio_base,
            hhdm_offset,
            vendor_id,
            device_id,
            mac: [0; 6],
            rx_desc_phys,
            tx_desc_phys,
            rx_bufs_phys,
            tx_bufs_phys,
            rx_cur: 0,
            tx_cur: 0,
            tx_packets: 0,
            rx_packets: 0,
            owns_dma: false,
        };
        drv.finish_init_after_reset();
        drv
    }

    #[inline]
    const fn is_rtl8125(&self) -> bool {
        self.device_id == 0x8125
    }

    #[inline]
    fn read_u8(&self, offset: u32) -> u8 {
        unsafe { read_volatile(self.mmio_base.wrapping_add(offset as u64) as *const u8) }
    }

    #[inline]
    fn write_u8(&self, offset: u32, val: u8) {
        unsafe { write_volatile(self.mmio_base.wrapping_add(offset as u64) as *mut u8, val) };
    }

    #[inline]
    fn write_u16(&self, offset: u32, val: u16) {
        unsafe { write_volatile(self.mmio_base.wrapping_add(offset as u64) as *mut u16, val) };
    }

    #[inline]
    #[allow(dead_code)]
    fn read_u16(&self, offset: u32) -> u16 {
        unsafe { read_volatile(self.mmio_base.wrapping_add(offset as u64) as *const u16) }
    }

    #[inline]
    #[allow(dead_code)]
    fn read_u32(&self, offset: u32) -> u32 {
        unsafe { read_volatile(self.mmio_base.wrapping_add(offset as u64) as *const u32) }
    }

    #[inline]
    fn write_u32(&self, offset: u32, val: u32) {
        unsafe { write_volatile(self.mmio_base.wrapping_add(offset as u64) as *mut u32, val) };
    }

    #[inline]
    fn rx_ring_ptr(&self) -> *mut RtlDesc {
        self.hhdm_offset.wrapping_add(self.rx_desc_phys) as *mut RtlDesc
    }

    #[inline]
    fn tx_ring_ptr(&self) -> *mut RtlDesc {
        self.hhdm_offset.wrapping_add(self.tx_desc_phys) as *mut RtlDesc
    }

    #[inline]
    fn rx_buf_phys(&self, idx: usize) -> u64 {
        self.rx_bufs_phys + (idx * DMA_BUF_SIZE) as u64
    }

    #[inline]
    fn tx_buf_phys(&self, idx: usize) -> u64 {
        self.tx_bufs_phys + (idx * DMA_BUF_SIZE) as u64
    }

    #[inline]
    fn rx_buf_virt(&self, idx: usize) -> *mut u8 {
        self.hhdm_offset.wrapping_add(self.rx_buf_phys(idx)) as *mut u8
    }

    #[inline]
    fn tx_buf_virt(&self, idx: usize) -> *mut u8 {
        self.hhdm_offset.wrapping_add(self.tx_buf_phys(idx)) as *mut u8
    }

    /// Reads current link status and negotiated speed (Mbps) from `PHYSTATUS`.
    pub fn link_status_and_speed(&self) -> (bool, u32) {
        decode_phystatus(self.device_id, self.read_u8(REG_PHYSTATUS))
    }
}

impl NetworkDevice for Rtl8168Driver {
    fn info(&self) -> NetDeviceInfo {
        let (link_up, speed_mbps) = self.link_status_and_speed();
        NetDeviceInfo {
            name: model_name(self.device_id).to_string(),
            driver_name: if self.is_rtl8125() {
                "rtl8125".to_string()
            } else {
                "rtl8168".to_string()
            },
            vendor_id: self.vendor_id,
            device_id: self.device_id,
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

        let idx = self.tx_cur;
        let desc_ptr = unsafe { self.tx_ring_ptr().add(idx) };

        let mut ready = false;
        for _ in 0..10_000 {
            let desc = unsafe { read_volatile(desc_ptr) };
            if (desc.opts1 & DESC_OWN) == 0 {
                ready = true;
                break;
            }
            cpu_pause();
        }
        if !ready {
            return Err(HalError::Busy);
        }

        let buf_ptr = self.tx_buf_virt(idx);
        let send_len = frame.len().max(60);
        let eor = if idx == RING_SIZE - 1 { DESC_EOR } else { 0 };
        let buf_pa = self.tx_buf_phys(idx);

        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf_ptr, frame.len());
            if send_len > frame.len() {
                core::ptr::write_bytes(buf_ptr.add(frame.len()), 0, send_len - frame.len());
            }
            let next_desc = RtlDesc {
                opts1: DESC_OWN | DESC_FS | DESC_LS | eor | ((send_len as u32) & DESC_LEN_MASK),
                opts2: 0,
                addr_lo: buf_pa as u32,
                addr_hi: (buf_pa >> 32) as u32,
            };
            write_volatile(desc_ptr, next_desc);
        }
        fence(Ordering::SeqCst);

        // Kick Normal Priority TX queue doorbell.
        if self.is_rtl8125() {
            self.write_u8(REG_TPPOLL_8125, TPPOLL_8125_NPQ);
        } else {
            self.write_u8(REG_TPPOLL, TPPOLL_NPQ);
        }

        self.tx_cur = (idx + 1) % RING_SIZE;
        self.tx_packets = self.tx_packets.saturating_add(1);
        Ok(())
    }

    fn recv_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, HalError> {
        fence(Ordering::Acquire);
        let idx = self.rx_cur;
        let desc_ptr = unsafe { self.rx_ring_ptr().add(idx) };
        let desc = unsafe { read_volatile(desc_ptr) };

        if (desc.opts1 & DESC_OWN) != 0 {
            return Ok(None);
        }

        let eor = if idx == RING_SIZE - 1 { DESC_EOR } else { 0 };
        let buf_pa = self.rx_buf_phys(idx);
        let raw_len = (desc.opts1 & DESC_LEN_MASK) as usize;

        // Realtek RX descriptors include the 4-byte trailing Ethernet FCS.
        let has_err = (desc.opts1 & DESC_RX_RES) != 0;
        let frame_len = raw_len.saturating_sub(4);

        if has_err || frame_len == 0 || frame_len > DMA_BUF_SIZE {
            unsafe {
                write_volatile(
                    desc_ptr,
                    RtlDesc {
                        opts1: DESC_OWN | eor | (DMA_BUF_SIZE as u32),
                        opts2: 0,
                        addr_lo: buf_pa as u32,
                        addr_hi: (buf_pa >> 32) as u32,
                    },
                );
            }
            fence(Ordering::SeqCst);
            self.rx_cur = (idx + 1) % RING_SIZE;
            return Ok(None);
        }

        if buf.len() < frame_len {
            return Err(HalError::BufferTooSmall);
        }

        let src_ptr = self.rx_buf_virt(idx);
        unsafe {
            core::ptr::copy_nonoverlapping(src_ptr, buf.as_mut_ptr(), frame_len);
            write_volatile(
                desc_ptr,
                RtlDesc {
                    opts1: DESC_OWN | eor | (DMA_BUF_SIZE as u32),
                    opts2: 0,
                    addr_lo: buf_pa as u32,
                    addr_hi: (buf_pa >> 32) as u32,
                },
            );
        }
        fence(Ordering::SeqCst);

        self.rx_cur = (idx + 1) % RING_SIZE;
        self.rx_packets = self.rx_packets.saturating_add(1);
        Ok(Some(frame_len))
    }
}

impl Drop for Rtl8168Driver {
    fn drop(&mut self) {
        if self.owns_dma {
            self.write_u8(REG_CMD, 0);
            if self.is_rtl8125() {
                self.write_u32(REG_IMR_8125, 0);
            } else {
                self.write_u16(REG_IMR_16, 0);
            }
            fence(Ordering::SeqCst);
            free_contiguous(self.rx_desc_phys, 1);
            free_contiguous(self.tx_desc_phys, 1);
            free_contiguous(self.rx_bufs_phys, BUF_RING_PAGES);
            free_contiguous(self.tx_bufs_phys, BUF_RING_PAGES);
        }
    }
}
