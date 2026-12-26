//! Native Intel e1000 / e1000e (`0x8086`) Gigabit Ethernet PCI/PCIe DMA NIC driver.
//!
//! Supported PCI devices include:
//! - `8086:100E` — Intel 82540EM Gigabit Ethernet (QEMU `-device e1000`)
//! - `8086:100F` — Intel 82545EM Gigabit Ethernet (VMware e1000)
//! - `8086:10D3` — Intel 82574L Gigabit Ethernet (QEMU/VMware `-device e1000e`)
//! - `8086:10EA` — Intel 82577LM Gigabit Ethernet
//! - `8086:10F5` — Intel 82567LM Gigabit Ethernet
//! - `8086:1502` — Intel 82579LM Gigabit Ethernet (6-series Sandy Bridge PCH)
//! - `8086:153A` — Intel I217-LM Gigabit Ethernet (8-series Haswell PCH)
//! - `8086:15B7` — Intel I219-LM Gigabit Ethernet (Skylake+ PCH)
//! - `8086:15B8` — Intel I219-V Gigabit Ethernet (Skylake+ desktop boards)

use alloc::string::ToString;
use core::hint::spin_loop as cpu_pause;
use core::mem::size_of;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use astralis_abi::{HalError, NetDeviceInfo, NetworkDevice};
use drivers_platform::pci::{PciBarKind, PciDevice};
use kernel_mm::frame::{alloc_contiguous, free_contiguous, PAGE_SIZE};

use crate::eth::is_valid_unicast_mac;

/// Intel PCI Vendor ID.
pub const INTEL_VENDOR_ID: u16 = 0x8086;

/// Supported Intel e1000 / e1000e PCI Device IDs.
pub const E1000_DEVICE_IDS: &[u16] = &[
    0x100E, // 82540EM (QEMU e1000)
    0x100F, // 82545EM (VMware e1000)
    0x1004, // 82543GC
    0x1019, // 82547EI
    0x107C, // 82541PI
    0x109A, // 82573L
    0x10D3, // 82574L (QEMU/VMware e1000e)
    0x10EA, // 82577LM
    0x10F5, // 82567LM
    0x1502, // 82579LM
    0x1503, // 82579V
    0x153A, // I217-LM
    0x153B, // I217-V
    0x15A1, // I218-V
    0x15B7, // I219-LM
    0x15B8, // I219-V
    0x15BC, // I219-LM (6)
    0x15D7, // I219-LM (4)
    0x15D8, // I219-V (4)
];

/// Number of descriptors in both RX and TX DMA rings.
pub const RING_SIZE: usize = 32;
/// DMA packet buffer size per descriptor (2 KiB).
pub const DMA_BUF_SIZE: usize = 2048;
/// Pages required for 32 x 2 KiB buffers (`64 KiB / 4 KiB = 16`).
const BUF_RING_PAGES: usize = (RING_SIZE * DMA_BUF_SIZE) / PAGE_SIZE;

// MMIO Register Offsets
pub const REG_CTRL: u32 = 0x0000;
pub const REG_STATUS: u32 = 0x0008;
pub const REG_EECD: u32 = 0x0010;
pub const REG_EERD: u32 = 0x0014;
pub const REG_ICR: u32 = 0x00C0;
pub const REG_IMS: u32 = 0x00D0;
pub const REG_IMC: u32 = 0x00D8;
pub const REG_RCTL: u32 = 0x0100;
pub const REG_TCTL: u32 = 0x0400;
pub const REG_TIPG: u32 = 0x0410;
pub const REG_RDBAL: u32 = 0x2800;
pub const REG_RDBAH: u32 = 0x2804;
pub const REG_RDLEN: u32 = 0x2808;
pub const REG_RDH: u32 = 0x2810;
pub const REG_RDT: u32 = 0x2818;
pub const REG_TDBAL: u32 = 0x3800;
pub const REG_TDBAH: u32 = 0x3804;
pub const REG_TDLEN: u32 = 0x3808;
pub const REG_TDH: u32 = 0x3810;
pub const REG_TDT: u32 = 0x3818;
pub const REG_MTA_BASE: u32 = 0x5200;
pub const REG_RAL0: u32 = 0x5400;
pub const REG_RAH0: u32 = 0x5404;

// CTRL register bits
pub const CTRL_FD: u32 = 1 << 0;
pub const CTRL_LRST: u32 = 1 << 3;
pub const CTRL_ASDE: u32 = 1 << 5;
pub const CTRL_SLU: u32 = 1 << 6;
pub const CTRL_ILOS: u32 = 1 << 7;
pub const CTRL_RST: u32 = 1 << 26;
pub const CTRL_VME: u32 = 1 << 30;
pub const CTRL_PHY_RST: u32 = 1 << 31;

// STATUS register bits
pub const STATUS_FD: u32 = 1 << 0;
pub const STATUS_LU: u32 = 1 << 1;
pub const STATUS_SPEED_SHIFT: u32 = 6;
pub const STATUS_SPEED_MASK: u32 = 0x3 << STATUS_SPEED_SHIFT;

// EERD register bits
pub const EERD_START: u32 = 1 << 0;
pub const EERD_DONE_E1000: u32 = 1 << 4;
pub const EERD_DONE_E1000E: u32 = 1 << 1;
pub const EERD_ADDR_SHIFT_E1000: u32 = 8;
pub const EERD_ADDR_SHIFT_E1000E: u32 = 2;

// RCTL register bits
pub const RCTL_EN: u32 = 1 << 1;
pub const RCTL_SBP: u32 = 1 << 2;
pub const RCTL_UPE: u32 = 1 << 3;
pub const RCTL_MPE: u32 = 1 << 4;
pub const RCTL_BAM: u32 = 1 << 15;
pub const RCTL_BSIZE_2048: u32 = 0 << 16;
pub const RCTL_SECRC: u32 = 1 << 26;

// TCTL register bits
pub const TCTL_EN: u32 = 1 << 1;
pub const TCTL_PSP: u32 = 1 << 3;
pub const TCTL_CT_SHIFT: u32 = 4;
pub const TCTL_COLD_SHIFT: u32 = 12;

// RAH0 Address Valid bit
pub const RAH_AV: u32 = 1 << 31;

// Legacy RX Descriptor status bits
pub const RSTA_DD: u8 = 1 << 0;
pub const RSTA_EOP: u8 = 1 << 1;

// Legacy TX Descriptor command / status bits
pub const TCMD_EOP: u8 = 1 << 0;
pub const TCMD_IFCS: u8 = 1 << 1;
pub const TCMD_RS: u8 = 1 << 3;
pub const TSTA_DD: u8 = 1 << 0;

/// Legacy 16-byte Intel e1000/e1000e Receive Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000RxDesc {
    pub addr: u64,
    pub length: u16,
    pub checksum: u16,
    pub status: u8,
    pub errors: u8,
    pub special: u16,
}

/// Legacy 16-byte Intel e1000/e1000e Transmit Descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000TxDesc {
    pub addr: u64,
    pub length: u16,
    pub cso: u8,
    pub cmd: u8,
    pub status: u8,
    pub css: u8,
    pub special: u16,
}

const _: () = {
    assert!(size_of::<E1000RxDesc>() == 16);
    assert!(size_of::<E1000TxDesc>() == 16);
    assert!(BUF_RING_PAGES == 16);
};

/// Returns `true` if `(vendor_id, device_id)` is a supported Intel e1000/e1000e NIC.
pub fn is_supported_pci(vendor_id: u16, device_id: u16) -> bool {
    vendor_id == INTEL_VENDOR_ID && E1000_DEVICE_IDS.contains(&device_id)
}

/// Returns `true` for newer e1000e / PCH controllers using 2-bit EERD address shift.
pub const fn is_e1000e_variant(device_id: u16) -> bool {
    matches!(
        device_id,
        0x109A
            | 0x10D3
            | 0x10EA
            | 0x10F5
            | 0x1502
            | 0x1503
            | 0x153A
            | 0x153B
            | 0x15A1
            | 0x15B7
            | 0x15B8
            | 0x15BC
            | 0x15D7
            | 0x15D8
    )
}

/// Human-readable Intel NIC model name for Device Manager and telemetry.
pub const fn model_name(device_id: u16) -> &'static str {
    match device_id {
        0x100E => "Intel 82540EM Gigabit Ethernet (e1000)",
        0x100F => "Intel 82545EM Gigabit Ethernet (e1000)",
        0x1004 => "Intel 82543GC Gigabit Ethernet",
        0x1019 => "Intel 82547EI Gigabit Ethernet",
        0x107C => "Intel 82541PI Gigabit Ethernet",
        0x109A => "Intel 82573L Gigabit Ethernet (e1000e)",
        0x10D3 => "Intel 82574L Gigabit Ethernet (e1000e)",
        0x10EA => "Intel 82577LM Gigabit Ethernet (e1000e)",
        0x10F5 => "Intel 82567LM Gigabit Ethernet (e1000e)",
        0x1502 => "Intel 82579LM Gigabit Ethernet (e1000e)",
        0x1503 => "Intel 82579V Gigabit Ethernet (e1000e)",
        0x153A => "Intel I217-LM Gigabit Ethernet (e1000e)",
        0x153B => "Intel I217-V Gigabit Ethernet (e1000e)",
        0x15A1 => "Intel I218-V Gigabit Ethernet (e1000e)",
        0x15B7 => "Intel I219-LM Gigabit Ethernet (e1000e)",
        0x15B8 => "Intel I219-V Gigabit Ethernet (e1000e)",
        0x15BC | 0x15D7 => "Intel I219-LM Gigabit Ethernet (e1000e)",
        0x15D8 => "Intel I219-V Gigabit Ethernet (e1000e)",
        _ => "Intel PRO/1000 Gigabit Ethernet",
    }
}

/// Decodes real link status and speed (Mbps) from the e1000 `STATUS` register (`0x0008`).
pub const fn decode_link_status(status_reg: u32) -> (bool, u32) {
    let link_up = (status_reg & STATUS_LU) != 0;
    if !link_up {
        return (false, 0);
    }
    let speed = match (status_reg & STATUS_SPEED_MASK) >> STATUS_SPEED_SHIFT {
        0 => 10,
        1 => 100,
        _ => 1000,
    };
    (true, speed)
}

/// Native Intel e1000 / e1000e DMA Network Interface Driver.
pub struct E1000Driver {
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

// Safety: `E1000Driver` owns exclusive access to its MMIO BAR and DMA descriptor rings.
unsafe impl Send for E1000Driver {}

impl E1000Driver {
    /// Probes and initializes an Intel e1000 / e1000e NIC from a discovered [`PciDevice`].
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
        if bar0.kind != PciBarKind::Memory || bar0.address == 0 {
            return Err(HalError::IoError);
        }

        let bar_size = (bar0.size as usize).max(128 * 1024);
        let hhdm = if pci.hhdm_offset != 0 {
            pci.hhdm_offset
        } else {
            kernel_mm::hhdm_offset()
        };
        let mmio_base = kernel_mm::map_mmio(bar0.address, bar_size)
            .unwrap_or_else(|_| hhdm.wrapping_add(bar0.address));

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

        // Safety: BAR0 is mapped MMIO and DMA rings are valid contiguous physical frames.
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

    /// Low-level initializer operating over pre-allocated MMIO and DMA regions
    /// (used both by [`Self::probe_pci`] and simulated-hardware host unit tests).
    ///
    /// # Safety
    /// - `mmio_base` must point to at least `0x6000` bytes of valid e1000 MMIO register space.
    /// - `hhdm_offset + {rx_desc_phys, tx_desc_phys, rx_bufs_phys, tx_bufs_phys}` must point
    ///   to valid writable DMA memory of the required ring/buffer sizes.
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

        // 1. Preserve pre-reset RAL0/RAH0 MAC (essential on Intel PCH I217/I219 where firmware seeds it).
        let pre_reset_mac = drv.read_mac_from_ral_rah();

        // 2. Mask all interrupts and issue software reset.
        drv.write_reg(REG_IMC, 0xFFFF_FFFF);
        let _ = drv.read_reg(REG_ICR);

        let ctrl = drv.read_reg(REG_CTRL);
        drv.write_reg(REG_CTRL, ctrl | CTRL_RST);
        for _ in 0..100_000 {
            if (drv.read_reg(REG_CTRL) & CTRL_RST) == 0 {
                break;
            }
            cpu_pause();
        }
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        kernel_arch::apic::busy_wait_us(1_000);

        // Mask interrupts again after reset.
        drv.write_reg(REG_IMC, 0xFFFF_FFFF);
        let _ = drv.read_reg(REG_ICR);

        // 3. Read MAC address via EEPROM (EERD) with RAL0/RAH0 fallback.
        let mac = drv
            .read_mac_from_eeprom()
            .filter(|&m| is_valid_unicast_mac(m))
            .or_else(|| {
                let post = drv.read_mac_from_ral_rah();
                if is_valid_unicast_mac(post) {
                    Some(post)
                } else {
                    None
                }
            })
            .or_else(|| {
                if is_valid_unicast_mac(pre_reset_mac) {
                    Some(pre_reset_mac)
                } else {
                    None
                }
            })
            .ok_or(HalError::IoError)?;
        drv.mac = mac;

        // 4. Bring link up via CTRL.SLU + Auto-Speed Detection + Full Duplex.
        let mut ctrl_up = drv.read_reg(REG_CTRL);
        ctrl_up |= CTRL_SLU | CTRL_ASDE | CTRL_FD;
        ctrl_up &= !(CTRL_RST | CTRL_LRST | CTRL_PHY_RST | CTRL_ILOS | CTRL_VME);
        drv.write_reg(REG_CTRL, ctrl_up);

        // 5. Clear Multicast Table Array (128 dwords) and program RAL0/RAH0 with AV bit.
        for i in 0..128u32 {
            drv.write_reg(REG_MTA_BASE + i * 4, 0);
        }
        let ral = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
        let rah = u32::from_le_bytes([mac[4], mac[5], 0, 0]) | RAH_AV;
        drv.write_reg(REG_RAL0, ral);
        drv.write_reg(REG_RAH0, rah);

        // 6. Setup 32-entry RX descriptor ring with 2 KiB DMA buffers.
        let rx_ring = drv.rx_ring_ptr();
        for i in 0..RING_SIZE {
            let desc = E1000RxDesc {
                addr: drv.rx_buf_phys(i),
                length: 0,
                checksum: 0,
                status: 0,
                errors: 0,
                special: 0,
            };
            write_volatile(rx_ring.add(i), desc);
        }
        fence(Ordering::SeqCst);

        drv.write_reg(REG_RDBAL, drv.rx_desc_phys as u32);
        drv.write_reg(REG_RDBAH, (drv.rx_desc_phys >> 32) as u32);
        drv.write_reg(REG_RDLEN, (RING_SIZE * size_of::<E1000RxDesc>()) as u32);
        drv.write_reg(REG_RDH, 0);
        drv.write_reg(REG_RDT, (RING_SIZE - 1) as u32);
        drv.write_reg(
            REG_RCTL,
            RCTL_EN | RCTL_BAM | RCTL_BSIZE_2048 | RCTL_SECRC,
        );

        // 7. Setup 32-entry TX descriptor ring with 2 KiB DMA buffers.
        let tx_ring = drv.tx_ring_ptr();
        for i in 0..RING_SIZE {
            let desc = E1000TxDesc {
                addr: drv.tx_buf_phys(i),
                length: 0,
                cso: 0,
                cmd: 0,
                status: TSTA_DD, // Ready for host reuse
                css: 0,
                special: 0,
            };
            write_volatile(tx_ring.add(i), desc);
        }
        fence(Ordering::SeqCst);

        drv.write_reg(REG_TDBAL, drv.tx_desc_phys as u32);
        drv.write_reg(REG_TDBAH, (drv.tx_desc_phys >> 32) as u32);
        drv.write_reg(REG_TDLEN, (RING_SIZE * size_of::<E1000TxDesc>()) as u32);
        drv.write_reg(REG_TDH, 0);
        drv.write_reg(REG_TDT, 0);
        // IEEE 802.3 Inter-Packet Gap (IPGT=10, IPGR1=8, IPGR2=6).
        drv.write_reg(REG_TIPG, 10 | (8 << 10) | (6 << 20));
        drv.write_reg(
            REG_TCTL,
            TCTL_EN | TCTL_PSP | (0x0F << TCTL_CT_SHIFT) | (0x40 << TCTL_COLD_SHIFT),
        );

        Ok(drv)
    }

    #[inline]
    fn read_reg(&self, offset: u32) -> u32 {
        unsafe { read_volatile(self.mmio_base.wrapping_add(offset as u64) as *const u32) }
    }

    #[inline]
    fn write_reg(&self, offset: u32, value: u32) {
        unsafe { write_volatile(self.mmio_base.wrapping_add(offset as u64) as *mut u32, value) };
    }

    #[inline]
    fn rx_ring_ptr(&self) -> *mut E1000RxDesc {
        self.hhdm_offset.wrapping_add(self.rx_desc_phys) as *mut E1000RxDesc
    }

    #[inline]
    fn tx_ring_ptr(&self) -> *mut E1000TxDesc {
        self.hhdm_offset.wrapping_add(self.tx_desc_phys) as *mut E1000TxDesc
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

    fn read_mac_from_ral_rah(&self) -> [u8; 6] {
        let ral = self.read_reg(REG_RAL0);
        let rah = self.read_reg(REG_RAH0);
        [
            (ral & 0xFF) as u8,
            ((ral >> 8) & 0xFF) as u8,
            ((ral >> 16) & 0xFF) as u8,
            ((ral >> 24) & 0xFF) as u8,
            (rah & 0xFF) as u8,
            ((rah >> 8) & 0xFF) as u8,
        ]
    }

    fn read_eeprom_word_with_format(&self, word_addr: u16, e1000e_fmt: bool) -> Option<u16> {
        let (addr_shift, done_bit) = if e1000e_fmt {
            (EERD_ADDR_SHIFT_E1000E, EERD_DONE_E1000E)
        } else {
            (EERD_ADDR_SHIFT_E1000, EERD_DONE_E1000)
        };
        let req = EERD_START | ((word_addr as u32) << addr_shift);
        self.write_reg(REG_EERD, req);
        for _ in 0..10_000 {
            let val = self.read_reg(REG_EERD);
            if (val & done_bit) != 0 {
                return Some((val >> 16) as u16);
            }
            cpu_pause();
        }
        None
    }

    fn read_mac_from_eeprom(&self) -> Option<[u8; 6]> {
        let primary_e1000e = is_e1000e_variant(self.device_id);
        let w0 = self.read_eeprom_word_with_format(0, primary_e1000e)?;
        let w1 = self.read_eeprom_word_with_format(1, primary_e1000e)?;
        let w2 = self.read_eeprom_word_with_format(2, primary_e1000e)?;
        Some([
            (w0 & 0xFF) as u8,
            (w0 >> 8) as u8,
            (w1 & 0xFF) as u8,
            (w1 >> 8) as u8,
            (w2 & 0xFF) as u8,
            (w2 >> 8) as u8,
        ])
    }

    /// Reads current link status and speed (Mbps) from the hardware `STATUS` register.
    pub fn link_status_and_speed(&self) -> (bool, u32) {
        decode_link_status(self.read_reg(REG_STATUS))
    }
}

impl NetworkDevice for E1000Driver {
    fn info(&self) -> NetDeviceInfo {
        let (link_up, speed_mbps) = self.link_status_and_speed();
        NetDeviceInfo {
            name: model_name(self.device_id).to_string(),
            driver_name: if is_e1000e_variant(self.device_id) {
                "e1000e".to_string()
            } else {
                "e1000".to_string()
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

        // Non-blocking bounded wait for descriptor DD bit.
        let mut ready = false;
        for _ in 0..10_000 {
            let desc = unsafe { read_volatile(desc_ptr) };
            if (desc.status & TSTA_DD) != 0 {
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
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf_ptr, frame.len());
            if send_len > frame.len() {
                core::ptr::write_bytes(buf_ptr.add(frame.len()), 0, send_len - frame.len());
            }
            let next_desc = E1000TxDesc {
                addr: self.tx_buf_phys(idx),
                length: send_len as u16,
                cso: 0,
                cmd: TCMD_EOP | TCMD_IFCS | TCMD_RS,
                status: 0,
                css: 0,
                special: 0,
            };
            write_volatile(desc_ptr, next_desc);
        }
        fence(Ordering::SeqCst);

        self.tx_cur = (idx + 1) % RING_SIZE;
        self.write_reg(REG_TDT, self.tx_cur as u32);
        self.tx_packets = self.tx_packets.saturating_add(1);
        Ok(())
    }

    fn recv_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, HalError> {
        fence(Ordering::Acquire);
        let idx = self.rx_cur;
        let desc_ptr = unsafe { self.rx_ring_ptr().add(idx) };
        let desc = unsafe { read_volatile(desc_ptr) };

        if (desc.status & RSTA_DD) == 0 {
            return Ok(None);
        }

        let frame_len = desc.length as usize;
        if desc.errors != 0 || frame_len == 0 || frame_len > DMA_BUF_SIZE {
            // Drop corrupted/empty frame and immediately recycle descriptor.
            unsafe {
                let reset_desc = E1000RxDesc {
                    addr: self.rx_buf_phys(idx),
                    length: 0,
                    checksum: 0,
                    status: 0,
                    errors: 0,
                    special: 0,
                };
                write_volatile(desc_ptr, reset_desc);
            }
            fence(Ordering::SeqCst);
            self.rx_cur = (idx + 1) % RING_SIZE;
            self.write_reg(REG_RDT, idx as u32);
            return Ok(None);
        }

        if buf.len() < frame_len {
            return Err(HalError::BufferTooSmall);
        }

        let src_ptr = self.rx_buf_virt(idx);
        unsafe {
            core::ptr::copy_nonoverlapping(src_ptr, buf.as_mut_ptr(), frame_len);
            let reset_desc = E1000RxDesc {
                addr: self.rx_buf_phys(idx),
                length: 0,
                checksum: 0,
                status: 0,
                errors: 0,
                special: 0,
            };
            write_volatile(desc_ptr, reset_desc);
        }
        fence(Ordering::SeqCst);

        self.rx_cur = (idx + 1) % RING_SIZE;
        self.write_reg(REG_RDT, idx as u32);
        self.rx_packets = self.rx_packets.saturating_add(1);
        Ok(Some(frame_len))
    }
}

impl Drop for E1000Driver {
    fn drop(&mut self) {
        if self.owns_dma {
            // Quiesce RX/TX engines before returning DMA pages to the frame allocator.
            self.write_reg(REG_RCTL, 0);
            self.write_reg(REG_TCTL, 0);
            self.write_reg(REG_IMC, 0xFFFF_FFFF);
            fence(Ordering::SeqCst);
            free_contiguous(self.rx_desc_phys, 1);
            free_contiguous(self.tx_desc_phys, 1);
            free_contiguous(self.rx_bufs_phys, BUF_RING_PAGES);
            free_contiguous(self.tx_bufs_phys, BUF_RING_PAGES);
        }
    }
}
