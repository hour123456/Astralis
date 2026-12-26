//! Dual-mode PCIe ECAM (MMCFG) + Legacy PCI (`0xCF8`/`0xCFC`) bus scanner,
//! BAR decoder, MSI/MSI-X capability engine, and comprehensive hardware identification DB.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use astralis_abi::PciDeviceSummary;

use crate::acpi::McfgInfo;
use crate::io;

/// Legacy PCI Configuration Mechanism #1 I/O ports.
pub const PCI_CONFIG_ADDRESS: u16 = 0x0CF8;
pub const PCI_CONFIG_DATA: u16 = 0x0CFC;

/// PCI Command Register bit masks (offset `0x04`).
pub const PCI_CMD_IO_SPACE: u16 = 1 << 0;
pub const PCI_CMD_MEMORY_SPACE: u16 = 1 << 1;
pub const PCI_CMD_BUS_MASTER: u16 = 1 << 2;
pub const PCI_CMD_INTX_DISABLE: u16 = 1 << 10;

/// PCI Status Register bit masks (offset `0x06`).
pub const PCI_STATUS_CAP_LIST: u16 = 1 << 4;

/// Standard PCI Capability IDs.
pub const PCI_CAP_ID_PM: u8 = 0x01;
pub const PCI_CAP_ID_MSI: u8 = 0x05;
pub const PCI_CAP_ID_VENDOR: u8 = 0x09;
pub const PCI_CAP_ID_PCIE: u8 = 0x10;
pub const PCI_CAP_ID_MSIX: u8 = 0x11;

/// PCI Base Address Register (BAR) address space kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PciBarKind {
    Memory,
    Io,
}

/// Decoded PCI Base Address Register (32-bit/64-bit MMIO or I/O port space).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciBar {
    pub index: u8,
    pub kind: PciBarKind,
    pub address: u64,
    pub size: u64,
    pub prefetchable: bool,
    pub is_64bit: bool,
}

/// Single entry in a PCI device's capability linked list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciCapability {
    pub id: u8,
    pub offset: u8,
}

/// Decoded PCI MSI (Message Signaled Interrupts, Capability ID `0x05`) structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsiCapability {
    pub offset: u8,
    pub is_64bit: bool,
    pub per_vector_masking: bool,
    pub max_vectors: u8,
    pub enabled: bool,
}

/// Decoded PCI MSI-X (Extended Message Signaled Interrupts, Capability ID `0x11`) structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsixCapability {
    pub offset: u8,
    pub table_size: u16,
    pub table_bir: u8,
    pub table_offset: u32,
    pub pba_bir: u8,
    pub pba_offset: u32,
    pub enabled: bool,
    pub function_masked: bool,
}

/// Configuration-space access mechanism for a discovered PCI/PCIe function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PciAccessMode {
    /// PCIe Enhanced Configuration Access Mechanism (MMCFG) from ACPI MCFG.
    Ecam {
        /// Physical base address of this exact `(segment, bus, dev, func)` 4 KiB config space.
        func_phys_base: u64,
        /// Active HHDM offset for MMIO reads/writes.
        hhdm_offset: u64,
    },
    /// Legacy PCI Configuration Mechanism #1 via I/O ports `0xCF8`/`0xCFC`.
    LegacyIo,
}

/// Abstraction over a single function's PCI/PCIe configuration space (enables host unit tests).
pub trait PciConfigSpace {
    fn cfg_read_u32(&self, offset: u16) -> u32;
    fn cfg_read_u16(&self, offset: u16) -> u16;
    fn cfg_read_u8(&self, offset: u16) -> u8;
    fn cfg_write_u32(&mut self, offset: u16, value: u32);
    fn cfg_write_u16(&mut self, offset: u16, value: u16);
    fn cfg_write_u8(&mut self, offset: u16, value: u8);
}

/// Full descriptor and register accessor for a discovered PCI / PCIe function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciDevice {
    pub segment: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub revision: u8,
    pub header_type: u8,
    pub subsystem_vendor_id: u16,
    pub subsystem_id: u16,
    pub irq_line: u8,
    pub irq_pin: u8,
    pub access: PciAccessMode,
    pub hhdm_offset: u64,
}

impl PciDevice {
    /// Returns `true` if this device uses PCIe ECAM (MMCFG) config access.
    pub const fn uses_ecam(&self) -> bool {
        matches!(self.access, PciAccessMode::Ecam { .. })
    }

    /// Reads a 32-bit value from PCI/PCIe configuration space at `offset`.
    pub fn read_u32(&self, offset: u16) -> u32 {
        match self.access {
            PciAccessMode::Ecam {
                func_phys_base,
                hhdm_offset,
            } => {
                if offset > 4092 {
                    return 0xFFFF_FFFF;
                }
                let virt = hhdm_offset.wrapping_add(func_phys_base).wrapping_add((offset & !3) as u64);
                unsafe { io::mmio_read_u32(virt) }
            }
            PciAccessMode::LegacyIo => {
                if offset > 252 {
                    return 0xFFFF_FFFF;
                }
                legacy_read_u32(self.bus, self.device, self.function, (offset & 0xFC) as u8)
            }
        }
    }

    /// Reads a 16-bit value from PCI/PCIe configuration space at `offset`.
    pub fn read_u16(&self, offset: u16) -> u16 {
        match self.access {
            PciAccessMode::Ecam {
                func_phys_base,
                hhdm_offset,
            } => {
                if offset > 4094 {
                    return 0xFFFF;
                }
                let virt = hhdm_offset.wrapping_add(func_phys_base).wrapping_add((offset & !1) as u64);
                unsafe { io::mmio_read_u16(virt) }
            }
            PciAccessMode::LegacyIo => {
                if offset > 254 {
                    return 0xFFFF;
                }
                let dword = legacy_read_u32(self.bus, self.device, self.function, (offset & 0xFC) as u8);
                ((dword >> ((offset & 2) * 8)) & 0xFFFF) as u16
            }
        }
    }

    /// Reads an 8-bit value from PCI/PCIe configuration space at `offset`.
    pub fn read_u8(&self, offset: u16) -> u8 {
        match self.access {
            PciAccessMode::Ecam {
                func_phys_base,
                hhdm_offset,
            } => {
                if offset > 4095 {
                    return 0xFF;
                }
                let virt = hhdm_offset.wrapping_add(func_phys_base).wrapping_add(offset as u64);
                unsafe { io::mmio_read_u8(virt) }
            }
            PciAccessMode::LegacyIo => {
                if offset > 255 {
                    return 0xFF;
                }
                let dword = legacy_read_u32(self.bus, self.device, self.function, (offset & 0xFC) as u8);
                ((dword >> ((offset & 3) * 8)) & 0xFF) as u8
            }
        }
    }

    /// Writes a 32-bit value to PCI/PCIe configuration space at `offset`.
    pub fn write_u32(&self, offset: u16, value: u32) {
        match self.access {
            PciAccessMode::Ecam {
                func_phys_base,
                hhdm_offset,
            } => {
                if offset <= 4092 {
                    let virt = hhdm_offset.wrapping_add(func_phys_base).wrapping_add((offset & !3) as u64);
                    unsafe { io::mmio_write_u32(virt, value) };
                }
            }
            PciAccessMode::LegacyIo => {
                if offset <= 252 {
                    legacy_write_u32(
                        self.bus,
                        self.device,
                        self.function,
                        (offset & 0xFC) as u8,
                        value,
                    );
                }
            }
        }
    }

    /// Writes a 16-bit value to PCI/PCIe configuration space at `offset`.
    pub fn write_u16(&self, offset: u16, value: u16) {
        match self.access {
            PciAccessMode::Ecam {
                func_phys_base,
                hhdm_offset,
            } => {
                if offset <= 4094 {
                    let virt = hhdm_offset.wrapping_add(func_phys_base).wrapping_add((offset & !1) as u64);
                    unsafe { io::mmio_write_u16(virt, value) };
                }
            }
            PciAccessMode::LegacyIo => {
                if offset <= 254 {
                    legacy_write_u16(
                        self.bus,
                        self.device,
                        self.function,
                        (offset & 0xFE) as u8,
                        value,
                    );
                }
            }
        }
    }

    /// Writes an 8-bit value to PCI/PCIe configuration space at `offset`.
    pub fn write_u8(&self, offset: u16, value: u8) {
        match self.access {
            PciAccessMode::Ecam {
                func_phys_base,
                hhdm_offset,
            } => {
                if offset <= 4095 {
                    let virt = hhdm_offset.wrapping_add(func_phys_base).wrapping_add(offset as u64);
                    unsafe { io::mmio_write_u8(virt, value) };
                }
            }
            PciAccessMode::LegacyIo => {
                if offset <= 255 {
                    legacy_write_u8(self.bus, self.device, self.function, offset as u8, value);
                }
            }
        }
    }

    /// Enables Bus Mastering, Memory Space, and I/O Space decoding in PCI Command (`0x04`).
    pub fn enable_bus_mastering(&self) {
        let cmd = self.read_u16(0x04);
        let next = cmd | PCI_CMD_IO_SPACE | PCI_CMD_MEMORY_SPACE | PCI_CMD_BUS_MASTER;
        if next != cmd {
            self.write_u16(0x04, next);
        }
    }

    /// Sets or clears PCI Command bit 10 (`Interrupt Disable`) to mask/unmask legacy INTx.
    pub fn set_intx_disabled(&self, disabled: bool) {
        let cmd = self.read_u16(0x04);
        let next = if disabled {
            cmd | PCI_CMD_INTX_DISABLE
        } else {
            cmd & !PCI_CMD_INTX_DISABLE
        };
        if next != cmd {
            self.write_u16(0x04, next);
        }
    }

    /// Maximum number of BAR slots for this header type (6 for normal device, 2 for bridge).
    pub const fn max_bar_count(&self) -> u8 {
        match self.header_type & 0x7F {
            0x00 => 6,
            0x01 => 2,
            _ => 0,
        }
    }

    /// Non-destructively reads the base address and type of BAR `bar_index` (with `size = 0`).
    pub fn bar_address(&self, bar_index: u8) -> Option<PciBar> {
        let max_bars = self.max_bar_count();
        if bar_index >= max_bars {
            return None;
        }
        let off = 0x10u16 + (bar_index as u16) * 4;
        let raw = self.read_u32(off);
        if raw == 0 || raw == 0xFFFF_FFFF {
            return None;
        }
        if (raw & 1) != 0 {
            let addr = (raw & 0xFFFF_FFFC) as u64;
            if addr == 0 {
                return None;
            }
            Some(PciBar {
                index: bar_index,
                kind: PciBarKind::Io,
                address: addr,
                size: 0,
                prefetchable: false,
                is_64bit: false,
            })
        } else {
            let mem_type = (raw >> 1) & 0x03;
            let prefetchable = (raw & 0x08) != 0;
            if mem_type == 0x02 {
                if bar_index + 1 >= max_bars {
                    return None;
                }
                let hi = self.read_u32(off + 4);
                let addr = ((hi as u64) << 32) | ((raw & 0xFFFF_FFF0) as u64);
                if addr == 0 {
                    return None;
                }
                Some(PciBar {
                    index: bar_index,
                    kind: PciBarKind::Memory,
                    address: addr,
                    size: 0,
                    prefetchable,
                    is_64bit: true,
                })
            } else {
                let addr = (raw & 0xFFFF_FFF0) as u64;
                if addr == 0 {
                    return None;
                }
                Some(PciBar {
                    index: bar_index,
                    kind: PciBarKind::Memory,
                    address: addr,
                    size: 0,
                    prefetchable,
                    is_64bit: false,
                })
            }
        }
    }

    /// Decodes a 32-bit/64-bit Memory or I/O BAR's physical base address and byte size.
    ///
    /// Temporarily disables I/O and Memory decoding while sizing the BAR, then restores
    /// both the BAR register(s) and PCI Command register cleanly.
    pub fn bar_address_and_size(&self, bar_index: u8) -> Option<PciBar> {
        let mut ops = DeviceConfigAdapter(self);
        decode_bar_with_ops(&mut ops, self.max_bar_count(), bar_index)
    }

    /// Decodes all active BARs for this device, skipping the upper half of 64-bit BAR pairs.
    pub fn all_bars(&self) -> Vec<PciBar> {
        let max_bars = self.max_bar_count();
        let mut bars = Vec::new();
        let mut idx = 0u8;
        while idx < max_bars {
            if let Some(bar) = self.bar_address_and_size(idx) {
                let step = if bar.is_64bit { 2 } else { 1 };
                bars.push(bar);
                idx += step;
            } else {
                idx += 1;
            }
        }
        bars
    }

    /// Enumerates all PCI capabilities in this function's capability list.
    pub fn capabilities(&self) -> Vec<PciCapability> {
        let ops = DeviceConfigAdapter(self);
        enumerate_capabilities_with_ops(&ops)
    }

    /// Finds the configuration-space byte offset of the first capability matching `cap_id`.
    pub fn find_capability(&self, cap_id: u8) -> Option<u8> {
        self.capabilities()
            .into_iter()
            .find(|c| c.id == cap_id)
            .map(|c| c.offset)
    }

    /// Parses the MSI capability (`0x05`) if supported by this device.
    pub fn parse_msi(&self) -> Option<MsiCapability> {
        let ops = DeviceConfigAdapter(self);
        parse_msi_with_ops(&ops)
    }

    /// Parses the MSI-X capability (`0x11`) if supported by this device.
    pub fn parse_msix(&self) -> Option<MsixCapability> {
        let ops = DeviceConfigAdapter(self);
        parse_msix_with_ops(&ops)
    }

    /// Configures and enables single-vector MSI targeting `vector` on Local APIC `lapic_id`.
    ///
    /// Also disables legacy INTx in the PCI Command register. Returns `true` if MSI was enabled.
    pub fn enable_msi(&self, vector: u8, lapic_id: u8) -> bool {
        let mut ops = DeviceConfigAdapter(self);
        enable_msi_with_ops(&mut ops, vector, lapic_id)
    }

    /// Configures and enables MSI-X table entry `entry_index` targeting `vector` on `lapic_id`.
    ///
    /// Returns `true` if MSI-X was found, programmed via HHDM MMIO, and enabled.
    pub fn enable_msix(&self, entry_index: u16, vector: u8, lapic_id: u8) -> bool {
        let Some(msix) = self.parse_msix() else {
            return false;
        };
        if entry_index >= msix.table_size {
            return false;
        }
        let Some(bar) = self.bar_address(msix.table_bir) else {
            return false;
        };
        if bar.kind != PciBarKind::Memory {
            return false;
        }

        let entry_phys = bar
            .address
            .wrapping_add(msix.table_offset as u64)
            .wrapping_add((entry_index as u64) * 16);
        let entry_virt = self.hhdm_offset.wrapping_add(entry_phys);

        let msg_addr_lo = x86_msi_address(lapic_id);
        let msg_data = x86_msi_data(vector) as u32;

        self.enable_bus_mastering();
        unsafe {
            io::mmio_write_u32(entry_virt, msg_addr_lo);
            io::mmio_write_u32(entry_virt + 4, 0);
            io::mmio_write_u32(entry_virt + 8, msg_data);
            io::mmio_write_u32(entry_virt + 12, 0); // Clear vector mask bit
        }

        // Enable MSI-X (bit 15) and clear Function Mask (bit 14).
        let ctrl_off = (msix.offset as u16) + 2;
        let ctrl = self.read_u16(ctrl_off);
        self.write_u16(ctrl_off, (ctrl | (1 << 15)) & !(1 << 14));

        // Mask legacy INTx.
        self.set_intx_disabled(true);
        true
    }

    /// Returns a human-readable hardware description from the built-in PCI database.
    pub fn description(&self) -> String {
        describe_pci_device(
            self.vendor_id,
            self.device_id,
            self.class_code,
            self.subclass,
            self.prog_if,
        )
    }

    /// Converts this device into an ABI-level [`PciDeviceSummary`] for Device Manager / `lspci`.
    pub fn to_summary(&self, driver_bound: Option<String>) -> PciDeviceSummary {
        PciDeviceSummary {
            bus: self.bus,
            device: self.device,
            function: self.function,
            vendor_id: self.vendor_id,
            device_id: self.device_id,
            class_code: self.class_code,
            subclass: self.subclass,
            prog_if: self.prog_if,
            revision: self.revision,
            irq_line: self.irq_line,
            description: self.description(),
            driver_bound,
        }
    }
}

struct DeviceConfigAdapter<'a>(&'a PciDevice);

impl PciConfigSpace for DeviceConfigAdapter<'_> {
    fn cfg_read_u32(&self, offset: u16) -> u32 {
        self.0.read_u32(offset)
    }
    fn cfg_read_u16(&self, offset: u16) -> u16 {
        self.0.read_u16(offset)
    }
    fn cfg_read_u8(&self, offset: u16) -> u8 {
        self.0.read_u8(offset)
    }
    fn cfg_write_u32(&mut self, offset: u16, value: u32) {
        self.0.write_u32(offset, value);
    }
    fn cfg_write_u16(&mut self, offset: u16, value: u16) {
        self.0.write_u16(offset, value);
    }
    fn cfg_write_u8(&mut self, offset: u16, value: u8) {
        self.0.write_u8(offset, value);
    }
}

/// Computes the x86-64 Local APIC MSI Message Address for physical destination `lapic_id`.
#[inline]
pub const fn x86_msi_address(lapic_id: u8) -> u32 {
    0xFEE0_0000u32 | ((lapic_id as u32) << 12)
}

/// Computes the x86-64 MSI Message Data for edge-triggered Fixed delivery to `vector`.
#[inline]
pub const fn x86_msi_data(vector: u8) -> u16 {
    vector as u16
}

/// Decodes BAR `bar_index` address & size via a generic [`PciConfigSpace`].
pub fn decode_bar_with_ops<C: PciConfigSpace>(
    cfg: &mut C,
    max_bars: u8,
    bar_index: u8,
) -> Option<PciBar> {
    if bar_index >= max_bars {
        return None;
    }

    let off = 0x10u16 + (bar_index as u16) * 4;
    let orig_lo = cfg.cfg_read_u32(off);
    if orig_lo == 0xFFFF_FFFF {
        return None;
    }

    let orig_cmd = cfg.cfg_read_u16(0x04);
    cfg.cfg_write_u16(0x04, orig_cmd & !(PCI_CMD_IO_SPACE | PCI_CMD_MEMORY_SPACE));

    let result = if (orig_lo & 1) != 0 {
        // I/O Space BAR
        cfg.cfg_write_u32(off, 0xFFFF_FFFF);
        let mask = cfg.cfg_read_u32(off);
        cfg.cfg_write_u32(off, orig_lo);

        let masked = mask & 0xFFFF_FFFC;
        if masked == 0 {
            None
        } else {
            let size = (!masked).wrapping_add(1) as u64;
            let addr = (orig_lo & 0xFFFF_FFFC) as u64;
            Some(PciBar {
                index: bar_index,
                kind: PciBarKind::Io,
                address: addr,
                size,
                prefetchable: false,
                is_64bit: false,
            })
        }
    } else {
        // Memory Space BAR
        let mem_type = (orig_lo >> 1) & 0x03;
        let prefetchable = (orig_lo & 0x08) != 0;

        if mem_type == 0x02 {
            if bar_index + 1 >= max_bars {
                None
            } else {
                let orig_hi = cfg.cfg_read_u32(off + 4);
                cfg.cfg_write_u32(off, 0xFFFF_FFFF);
                cfg.cfg_write_u32(off + 4, 0xFFFF_FFFF);
                let mask_lo = cfg.cfg_read_u32(off);
                let mask_hi = cfg.cfg_read_u32(off + 4);
                cfg.cfg_write_u32(off, orig_lo);
                cfg.cfg_write_u32(off + 4, orig_hi);

                let mask64 = ((mask_hi as u64) << 32) | ((mask_lo & 0xFFFF_FFF0) as u64);
                if mask64 == 0 {
                    None
                } else {
                    let size = (!mask64).wrapping_add(1);
                    let addr = ((orig_hi as u64) << 32) | ((orig_lo & 0xFFFF_FFF0) as u64);
                    Some(PciBar {
                        index: bar_index,
                        kind: PciBarKind::Memory,
                        address: addr,
                        size,
                        prefetchable,
                        is_64bit: true,
                    })
                }
            }
        } else {
            cfg.cfg_write_u32(off, 0xFFFF_FFFF);
            let mask = cfg.cfg_read_u32(off);
            cfg.cfg_write_u32(off, orig_lo);

            let masked = mask & 0xFFFF_FFF0;
            if masked == 0 {
                None
            } else {
                let size = (!masked).wrapping_add(1) as u64;
                let addr = (orig_lo & 0xFFFF_FFF0) as u64;
                Some(PciBar {
                    index: bar_index,
                    kind: PciBarKind::Memory,
                    address: addr,
                    size,
                    prefetchable,
                    is_64bit: false,
                })
            }
        }
    };

    cfg.cfg_write_u16(0x04, orig_cmd);
    result
}

/// Walks the PCI capabilities linked list via a generic [`PciConfigSpace`].
pub fn enumerate_capabilities_with_ops<C: PciConfigSpace>(cfg: &C) -> Vec<PciCapability> {
    let status = cfg.cfg_read_u16(0x06);
    if (status & PCI_STATUS_CAP_LIST) == 0 {
        return Vec::new();
    }

    let mut caps = Vec::new();
    let mut ptr = cfg.cfg_read_u8(0x34) & 0xFC;
    let mut visited = [false; 64]; // 256 / 4 = 64 aligned dword slots

    for _ in 0..48 {
        if ptr < 0x40 {
            break;
        }
        let slot = (ptr >> 2) as usize;
        if visited[slot] {
            break;
        }
        visited[slot] = true;

        let id = cfg.cfg_read_u8(ptr as u16);
        let next = cfg.cfg_read_u8((ptr as u16) + 1) & 0xFC;
        caps.push(PciCapability { id, offset: ptr });
        if next == 0 {
            break;
        }
        ptr = next;
    }

    caps
}

/// Parses MSI capability (`0x05`) via a generic [`PciConfigSpace`].
pub fn parse_msi_with_ops<C: PciConfigSpace>(cfg: &C) -> Option<MsiCapability> {
    let cap = enumerate_capabilities_with_ops(cfg)
        .into_iter()
        .find(|c| c.id == PCI_CAP_ID_MSI)?;
    let ctrl = cfg.cfg_read_u16((cap.offset as u16) + 2);
    let mmc = ((ctrl >> 1) & 0x07).min(5);
    Some(MsiCapability {
        offset: cap.offset,
        is_64bit: (ctrl & (1 << 7)) != 0,
        per_vector_masking: (ctrl & (1 << 8)) != 0,
        max_vectors: 1u8 << mmc,
        enabled: (ctrl & 1) != 0,
    })
}

/// Parses MSI-X capability (`0x11`) via a generic [`PciConfigSpace`].
pub fn parse_msix_with_ops<C: PciConfigSpace>(cfg: &C) -> Option<MsixCapability> {
    let cap = enumerate_capabilities_with_ops(cfg)
        .into_iter()
        .find(|c| c.id == PCI_CAP_ID_MSIX)?;
    let off = cap.offset as u16;
    let ctrl = cfg.cfg_read_u16(off + 2);
    let table_raw = cfg.cfg_read_u32(off + 4);
    let pba_raw = cfg.cfg_read_u32(off + 8);
    Some(MsixCapability {
        offset: cap.offset,
        table_size: (ctrl & 0x07FF) + 1,
        table_bir: (table_raw & 0x07) as u8,
        table_offset: table_raw & !0x07,
        pba_bir: (pba_raw & 0x07) as u8,
        pba_offset: pba_raw & !0x07,
        enabled: (ctrl & (1 << 15)) != 0,
        function_masked: (ctrl & (1 << 14)) != 0,
    })
}

/// Programs and enables single-vector MSI via a generic [`PciConfigSpace`].
pub fn enable_msi_with_ops<C: PciConfigSpace>(cfg: &mut C, vector: u8, lapic_id: u8) -> bool {
    let Some(msi) = parse_msi_with_ops(cfg) else {
        return false;
    };

    let base = msi.offset as u16;
    let addr = x86_msi_address(lapic_id);
    let data = x86_msi_data(vector);

    cfg.cfg_write_u32(base + 4, addr);
    if msi.is_64bit {
        cfg.cfg_write_u32(base + 8, 0);
        cfg.cfg_write_u16(base + 12, data);
    } else {
        cfg.cfg_write_u16(base + 8, data);
    }

    // Clear Multiple Message Enable (bits 6:4 -> 1 vector) and set MSI Enable (bit 0).
    let ctrl = cfg.cfg_read_u16(base + 2);
    let next_ctrl = (ctrl & !(0x07 << 4)) | 1;
    cfg.cfg_write_u16(base + 2, next_ctrl);

    // Silence legacy INTx pin.
    let cmd = cfg.cfg_read_u16(0x04);
    cfg.cfg_write_u16(0x04, cmd | PCI_CMD_INTX_DISABLE);
    true
}

/// Legacy PCI `0xCF8`/`0xCFC` 32-bit configuration read.
pub fn legacy_read_u32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let addr = 0x8000_0000u32
        | ((bus as u32) << 16)
        | (((device & 0x1F) as u32) << 11)
        | (((function & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32);
    unsafe {
        io::outl(PCI_CONFIG_ADDRESS, addr);
        io::inl(PCI_CONFIG_DATA)
    }
}

/// Legacy PCI `0xCF8`/`0xCFC` 32-bit configuration write.
pub fn legacy_write_u32(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    let addr = 0x8000_0000u32
        | ((bus as u32) << 16)
        | (((device & 0x1F) as u32) << 11)
        | (((function & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32);
    unsafe {
        io::outl(PCI_CONFIG_ADDRESS, addr);
        io::outl(PCI_CONFIG_DATA, value);
    }
}

/// Legacy PCI `0xCF8`/`0xCFC` 16-bit configuration write without clobbering adjacent RW1C bits.
pub fn legacy_write_u16(bus: u8, device: u8, function: u8, offset: u8, value: u16) {
    let addr = 0x8000_0000u32
        | ((bus as u32) << 16)
        | (((device & 0x1F) as u32) << 11)
        | (((function & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32);
    unsafe {
        io::outl(PCI_CONFIG_ADDRESS, addr);
        io::outw(PCI_CONFIG_DATA + ((offset & 2) as u16), value);
    }
}

/// Legacy PCI `0xCF8`/`0xCFC` 8-bit configuration write without clobbering adjacent RW1C bits.
pub fn legacy_write_u8(bus: u8, device: u8, function: u8, offset: u8, value: u8) {
    let addr = 0x8000_0000u32
        | ((bus as u32) << 16)
        | (((device & 0x1F) as u32) << 11)
        | (((function & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32);
    unsafe {
        io::outl(PCI_CONFIG_ADDRESS, addr);
        io::outb(PCI_CONFIG_DATA + ((offset & 3) as u16), value);
    }
}

/// Scans all PCI/PCIe devices using ACPI MCFG ECAM when available, falling back to `0xCF8`/`0xCFC`.
pub fn scan_all_devices(mcfg: Option<&McfgInfo>, hhdm_offset: u64) -> Vec<PciDevice> {
    let mut devices = Vec::new();
    let mut visited_buses = [false; 256];

    if let Some(mcfg_info) = mcfg {
        if !mcfg_info.regions.is_empty() {
            for region in &mcfg_info.regions {
                // On segment 0 start from bus 0 (and discover downstream buses recursively
                // while also scanning start_bus..=end_bus when compact).
                let mut bus_queue = Vec::new();
                bus_queue.push(region.start_bus);
                // Also probe root host bridges on bus 0 if start_bus == 0
                let mut q_idx = 0;
                while q_idx < bus_queue.len() {
                    let bus = bus_queue[q_idx];
                    q_idx += 1;
                    if region.segment_group == 0 {
                        if visited_buses[bus as usize] {
                            continue;
                        }
                        visited_buses[bus as usize] = true;
                    }
                    scan_bus(
                        region.segment_group,
                        bus,
                        Some(mcfg_info),
                        hhdm_offset,
                        &mut devices,
                        &mut bus_queue,
                    );
                }
            }
            if !devices.is_empty() {
                return devices;
            }
        }
    }

    // Legacy PCI Mechanism #1 fallback (0xCF8/0xCFC)
    let mut bus_queue = Vec::new();
    bus_queue.push(0u8);
    // Check if root host bridge 00:00.0 is multi-function (multiple PCI host controllers).
    let root_ht = ((legacy_read_u32(0, 0, 0, 0x0C) >> 16) & 0xFF) as u8;
    if (root_ht & 0x80) != 0 {
        for func in 1..8u8 {
            if (legacy_read_u32(0, 0, func, 0x00) & 0xFFFF) != 0xFFFF {
                bus_queue.push(func);
            }
        }
    }

    visited_buses = [false; 256];
    let mut q_idx = 0;
    while q_idx < bus_queue.len() {
        let bus = bus_queue[q_idx];
        q_idx += 1;
        if visited_buses[bus as usize] {
            continue;
        }
        visited_buses[bus as usize] = true;
        scan_bus(0, bus, None, hhdm_offset, &mut devices, &mut bus_queue);
    }

    devices
}

fn scan_bus(
    segment: u16,
    bus: u8,
    mcfg: Option<&McfgInfo>,
    hhdm_offset: u64,
    out: &mut Vec<PciDevice>,
    bus_queue: &mut Vec<u8>,
) {
    for dev in 0..32u8 {
        let Some(f0) = probe_function(segment, bus, dev, 0, mcfg, hhdm_offset) else {
            continue;
        };
        let is_multifunc = (f0.header_type & 0x80) != 0;
        enqueue_bridge_buses(&f0, bus_queue);
        out.push(f0);

        if is_multifunc {
            for func in 1..8u8 {
                if let Some(f) = probe_function(segment, bus, dev, func, mcfg, hhdm_offset) {
                    enqueue_bridge_buses(&f, bus_queue);
                    out.push(f);
                }
            }
        }
    }
}

fn enqueue_bridge_buses(dev: &PciDevice, bus_queue: &mut Vec<u8>) {
    // Class 0x06, Subclass 0x04 = PCI-to-PCI Bridge (Header Type 1)
    if dev.class_code == 0x06 && dev.subclass == 0x04 {
        let secondary_bus = dev.read_u8(0x19);
        let subordinate_bus = dev.read_u8(0x1A);
        if secondary_bus != 0 && secondary_bus <= subordinate_bus {
            for b in secondary_bus..=subordinate_bus {
                if !bus_queue.contains(&b) {
                    bus_queue.push(b);
                }
            }
        } else if secondary_bus != 0 && !bus_queue.contains(&secondary_bus) {
            bus_queue.push(secondary_bus);
        }
    }
}

fn probe_function(
    segment: u16,
    bus: u8,
    device: u8,
    function: u8,
    mcfg: Option<&McfgInfo>,
    hhdm_offset: u64,
) -> Option<PciDevice> {
    let access = match mcfg.and_then(|m| m.config_phys_addr(segment, bus, device, function, 0)) {
        Some(func_phys_base) => PciAccessMode::Ecam {
            func_phys_base,
            hhdm_offset,
        },
        None => PciAccessMode::LegacyIo,
    };

    let probe = PciDevice {
        segment,
        bus,
        device,
        function,
        vendor_id: 0xFFFF,
        device_id: 0xFFFF,
        class_code: 0,
        subclass: 0,
        prog_if: 0,
        revision: 0,
        header_type: 0,
        subsystem_vendor_id: 0,
        subsystem_id: 0,
        irq_line: 0,
        irq_pin: 0,
        access,
        hhdm_offset,
    };

    let id_reg = probe.read_u32(0x00);
    let vendor_id = (id_reg & 0xFFFF) as u16;
    if vendor_id == 0xFFFF || vendor_id == 0x0000 {
        return None;
    }
    let device_id = ((id_reg >> 16) & 0xFFFF) as u16;

    let class_reg = probe.read_u32(0x08);
    let revision = (class_reg & 0xFF) as u8;
    let prog_if = ((class_reg >> 8) & 0xFF) as u8;
    let subclass = ((class_reg >> 16) & 0xFF) as u8;
    let class_code = ((class_reg >> 24) & 0xFF) as u8;

    let header_type = probe.read_u8(0x0E);
    let (subsystem_vendor_id, subsystem_id) = if (header_type & 0x7F) == 0x00 {
        let sub = probe.read_u32(0x2C);
        ((sub & 0xFFFF) as u16, ((sub >> 16) & 0xFFFF) as u16)
    } else {
        (0, 0)
    };
    let irq_line = probe.read_u8(0x3C);
    let irq_pin = probe.read_u8(0x3D);

    Some(PciDevice {
        segment,
        bus,
        device,
        function,
        vendor_id,
        device_id,
        class_code,
        subclass,
        prog_if,
        revision,
        header_type,
        subsystem_vendor_id,
        subsystem_id,
        irq_line,
        irq_pin,
        access,
        hhdm_offset,
    })
}

/// Converts a slice of discovered [`PciDevice`]s into [`PciDeviceSummary`] entries for Device Manager & `lspci`.
pub fn export_summaries(devices: &[PciDevice]) -> Vec<PciDeviceSummary> {
    devices.iter().map(|d| d.to_summary(None)).collect()
}

/// Detects the primary motherboard chipset name from the discovered PCI topology.
pub fn detect_motherboard_chipset(devices: &[PciDevice]) -> String {
    // 1. Prefer LPC / eSPI ISA Bridge (class 0x06, subclass 0x01) — identifies PCH / SB / FCH directly.
    if let Some(lpc) = devices
        .iter()
        .find(|d| d.class_code == 0x06 && d.subclass == 0x01)
    {
        return lpc.description();
    }
    // 2. Fallback to Host Bridge (class 0x06, subclass 0x00) at 00:00.0.
    if let Some(host) = devices
        .iter()
        .find(|d| d.class_code == 0x06 && d.subclass == 0x00)
    {
        return host.description();
    }
    String::from("Generic x86-64 Platform Chipset")
}

// ============================================================================
// Comprehensive Chipset & Hardware Identification Database
// ============================================================================

/// Returns the human-readable vendor name for a PCI Vendor ID.
pub const fn vendor_name(vendor_id: u16) -> &'static str {
    match vendor_id {
        0x8086 => "Intel Corporation",
        0x1022 => "AMD",
        0x1002 => "AMD/ATI",
        0x10DE => "NVIDIA Corporation",
        0x15AD => "VMware Inc.",
        0x10EC => "Realtek Semiconductor",
        0x1AF4 => "Red Hat / VirtIO",
        0x1234 => "QEMU / Bochs",
        0x1B36 => "Red Hat / QEMU",
        0x14E4 => "Broadcom Inc.",
        0x1969 => "Qualcomm Atheros",
        0x1B21 => "ASMedia Technology",
        0x1912 => "Renesas Electronics",
        0x144D => "Samsung Electronics",
        0x15B7 => "Western Digital / SanDisk",
        0x2646 => "Kingston Technology",
        0xC0A9 => "Micron / Crucial",
        0x1C5C => "SK hynix",
        0x1102 => "Creative Labs",
        0x80EE => "Oracle VirtualBox",
        0x1000 => "Broadcom / LSI Logic",
        0x106B => "Apple Inc.",
        _ => "Unknown Vendor",
    }
}

/// Returns a human-readable class/subclass/prog-if description for any PCI function.
pub const fn class_description(class: u8, subclass: u8, prog_if: u8) -> &'static str {
    match (class, subclass, prog_if) {
        (0x01, 0x01, _) => "IDE Storage Controller",
        (0x01, 0x04, _) => "RAID Storage Controller",
        (0x01, 0x06, 0x01) => "SATA AHCI Controller",
        (0x01, 0x06, _) => "SATA Storage Controller",
        (0x01, 0x07, _) => "Serial Attached SCSI (SAS) Controller",
        (0x01, 0x08, 0x02) => "NVMe Express SSD Controller",
        (0x01, 0x08, _) => "Non-Volatile Memory Controller",
        (0x01, _, _) => "Mass Storage Controller",

        (0x02, 0x00, _) => "Ethernet Network Controller",
        (0x02, 0x80, _) => "Wireless Network Controller",
        (0x02, _, _) => "Network Controller",

        (0x03, 0x00, _) => "VGA Compatible GPU",
        (0x03, 0x02, _) => "3D Graphics Controller",
        (0x03, _, _) => "Display Controller",

        (0x04, 0x01, _) => "Multimedia Audio Controller",
        (0x04, 0x03, _) => "High Definition Audio (HDA) Controller",
        (0x04, _, _) => "Multimedia Controller",

        (0x05, _, _) => "Memory Controller",

        (0x06, 0x00, _) => "Host / DRAM Bridge",
        (0x06, 0x01, _) => "ISA / LPC Bridge",
        (0x06, 0x04, _) => "PCI-to-PCI Bridge",
        (0x06, 0x80, _) => "Platform Bridge Device",
        (0x06, _, _) => "Bridge Device",

        (0x07, _, _) => "Simple Communication Controller",
        (0x08, 0x00, _) => "PIC / I/O APIC Controller",
        (0x08, 0x05, _) => "SD Host Controller",
        (0x08, 0x80, _) => "System Peripheral",
        (0x08, _, _) => "Base System Peripheral",

        (0x0C, 0x03, 0x00) => "USB 1.1 UHCI Host Controller",
        (0x0C, 0x03, 0x10) => "USB 1.1 OHCI Host Controller",
        (0x0C, 0x03, 0x20) => "USB 2.0 EHCI Host Controller",
        (0x0C, 0x03, 0x30) => "USB 3.0+ xHCI Host Controller",
        (0x0C, 0x03, _) => "USB Host Controller",
        (0x0C, 0x05, _) => "SMBus Controller",
        (0x0C, _, _) => "Serial Bus Controller",

        (0x0D, _, _) => "Wireless Controller",
        _ => "PCI Function",
    }
}

/// Identifies a PCI/PCIe device using the comprehensive Intel/AMD/VMware/NVIDIA/Realtek/QEMU DB.
pub fn describe_pci_device(
    vendor: u16,
    device: u16,
    class: u8,
    subclass: u8,
    prog_if: u8,
) -> String {
    if let Some(exact) = lookup_exact_device(vendor, device, class, subclass, prog_if) {
        return exact.to_string();
    }

    format!(
        "{} {} [{:04X}:{:04X}]",
        vendor_name(vendor),
        class_description(class, subclass, prog_if),
        vendor,
        device
    )
}

fn lookup_exact_device(
    vendor: u16,
    device: u16,
    class: u8,
    subclass: u8,
    prog_if: u8,
) -> Option<&'static str> {
    match vendor {
        // ====================================================================
        // Intel Corporation (0x8086)
        // ====================================================================
        0x8086 => match device {
            // Intel 6-Series (Cougar Point: Z68/Z67, P67, H67, Q65, Q67, B65, H61, C20x, Mobile)
            0x1C44 => Some("Intel Z68/Z67 Express LPC Controller (6-Series PCH)"),
            0x1C46 => Some("Intel P67 Express LPC Controller (6-Series PCH)"),
            0x1C47 => Some("Intel UM67 Express LPC Controller (6-Series Mobile PCH)"),
            0x1C49 => Some("Intel HM65 Express LPC Controller (6-Series Mobile PCH)"),
            0x1C4A => Some("Intel H67 Express LPC Controller (6-Series PCH)"),
            0x1C4B => Some("Intel HM67 Express LPC Controller (6-Series Mobile PCH)"),
            0x1C4C => Some("Intel Q65 Express LPC Controller (6-Series PCH)"),
            0x1C4D => Some("Intel QS67 Express LPC Controller (6-Series Mobile PCH)"),
            0x1C4E => Some("Intel Q67 Express LPC Controller (6-Series PCH)"),
            0x1C4F => Some("Intel QM67 Express LPC Controller (6-Series Mobile PCH)"),
            0x1C50 => Some("Intel B65 Express LPC Controller (6-Series PCH)"),
            0x1C52 => Some("Intel C202 Server LPC Controller (6-Series PCH)"),
            0x1C54 => Some("Intel C204 Server LPC Controller (6-Series PCH)"),
            0x1C56 => Some("Intel C206 Workstation LPC Controller (6-Series PCH)"),
            0x1C5C => Some("Intel H61 Express LPC Controller (6-Series PCH)"),
            0x1C00..=0x1C09 => Some("Intel 6-Series/C200 SATA AHCI/RAID Controller"),
            0x1C10..=0x1C1F => Some("Intel 6-Series/C200 PCIe Root Port"),
            0x1C20 => Some("Intel 6-Series/C200 High Definition Audio Controller"),
            0x1C22 => Some("Intel 6-Series/C200 SMBus Controller"),
            0x1C26 | 0x1C2D => Some("Intel 6-Series/C200 USB 2.0 EHCI Controller"),
            0x1C3A => Some("Intel 6-Series/C200 Management Engine Interface (MEI)"),

            // Intel Sandy Bridge / Ivy Bridge Host & Integrated Graphics
            0x0100 | 0x0104 | 0x0108 | 0x010C => {
                Some("Intel 2nd Gen Core (Sandy Bridge) DRAM/Host Bridge")
            }
            0x0101 | 0x0105 | 0x0109 => Some("Intel Sandy Bridge PCIe x16 Root Port"),
            0x0102 | 0x0106 | 0x0112 | 0x0116 | 0x0122 | 0x0126 => {
                Some("Intel HD Graphics 2000/3000 (Sandy Bridge)")
            }
            0x0150 | 0x0154 | 0x0158 => Some("Intel 3rd Gen Core (Ivy Bridge) DRAM/Host Bridge"),
            0x0152 | 0x0162 | 0x0166 => Some("Intel HD Graphics 2500/4000 (Ivy Bridge)"),

            // Intel 7-Series (Panther Point: Z77/Z75/H77/Q77/B75/HM77)
            0x1E44 => Some("Intel Z77 Express LPC Controller (7-Series PCH)"),
            0x1E46 => Some("Intel Z75 Express LPC Controller (7-Series PCH)"),
            0x1E47 => Some("Intel Q77 Express LPC Controller (7-Series PCH)"),
            0x1E48 => Some("Intel Q75 Express LPC Controller (7-Series PCH)"),
            0x1E49 => Some("Intel B75 Express LPC Controller (7-Series PCH)"),
            0x1E4A => Some("Intel H77 Express LPC Controller (7-Series PCH)"),
            0x1E55..=0x1E5F => Some("Intel 7-Series Mobile/Server LPC Controller (PCH)"),
            0x1E31 => Some("Intel 7-Series/C210 USB 3.0 xHCI Host Controller"),
            0x1E02 | 0x1E03 => Some("Intel 7-Series/C210 SATA AHCI Controller"),
            0x1E20 => Some("Intel 7-Series/C210 High Definition Audio Controller"),
            0x1E26 | 0x1E2D => Some("Intel 7-Series/C210 USB 2.0 EHCI Controller"),

            // Intel 8/9-Series (Lynx Point / Wildcat Point: Z87/H87/B85/H81/Z97/H97)
            0x8C44 => Some("Intel Z87 Express LPC Controller (8-Series PCH)"),
            0x8C46 => Some("Intel Z85 Express LPC Controller (8-Series PCH)"),
            0x8C4A => Some("Intel H87 Express LPC Controller (8-Series PCH)"),
            0x8C4C => Some("Intel Q85 Express LPC Controller (8-Series PCH)"),
            0x8C4E => Some("Intel Q87 Express LPC Controller (8-Series PCH)"),
            0x8C50 => Some("Intel B85 Express LPC Controller (8-Series PCH)"),
            0x8C5C => Some("Intel H81 Express LPC Controller (8-Series PCH)"),
            0x8CC4 => Some("Intel Z97 Express LPC Controller (9-Series PCH)"),
            0x8CC6 => Some("Intel H97 Express LPC Controller (9-Series PCH)"),
            0x8C31 | 0x8CB1 => Some("Intel 8/9-Series USB 3.0 xHCI Host Controller"),
            0x8C02 | 0x8C82 => Some("Intel 8/9-Series SATA AHCI Controller"),

            // Intel 100/200/300-Series (Skylake..Coffee Lake)
            0xA143..=0xA150 => Some("Intel 100-Series/C230 LPC/eSPI Chipset (Z170/H170/B150/H110)"),
            0xA2C4..=0xA2D3 => Some("Intel 200/Z370-Series LPC/eSPI Chipset (Z270/H270/B250/Z370)"),
            0xA303..=0xA30E => Some("Intel 300-Series LPC/eSPI Chipset (Z390/H370/B360/H310)"),
            0xA12F | 0xA2AF | 0xA36D => Some("Intel 100/200/300-Series USB 3.1 xHCI Host Controller"),
            0xA102 | 0xA282 | 0xA352 => Some("Intel 100/200/300-Series SATA AHCI Controller"),

            // Intel 400/500/600/700/800-Series (Comet Lake..Raptor/Arrow Lake)
            0x0684..=0x068E => Some("Intel 400-Series LPC/eSPI Chipset (Z490/H470/B460/H410)"),
            0x4384..=0x438E => Some("Intel 500-Series LPC/eSPI Chipset (Z590/B560/H510)"),
            0x7A84..=0x7A8E => Some("Intel 600-Series LPC/eSPI Chipset (Z690/H670/B660/H610)"),
            0x7A04..=0x7A0E => Some("Intel 700-Series LPC/eSPI Chipset (Z790/H770/B760)"),
            0xAE00..=0xAE0F | 0x7F00..=0x7F0F => {
                Some("Intel 800-Series LPC/eSPI Chipset (Z890/B860/H810)")
            }
            0x06ED | 0x43ED | 0x7AE0 | 0x7A60 | 0x7F6E => {
                Some("Intel 400-800 Series USB 3.2 xHCI Host Controller")
            }

            // Intel Q35 / ICH9 / PIIX4 / 440FX / 440BX (QEMU & VMware virtual chipsets)
            0x1237 => Some("Intel 440FX - 82441FX PMC Host Bridge"),
            0x7000 => Some("Intel 82371SB PIIX3 ISA Bridge"),
            0x7010 => Some("Intel 82371SB PIIX3 IDE Controller"),
            0x7020 => Some("Intel 82371SB PIIX3 USB UHCI Controller"),
            0x7110 => Some("Intel 82371AB/EB/MB PIIX4 ISA Bridge"),
            0x7111 => Some("Intel 82371AB/EB/MB PIIX4 IDE Controller"),
            0x7112 => Some("Intel 82371AB/EB/MB PIIX4 USB UHCI Controller"),
            0x7113 => Some("Intel 82371AB/EB/MB PIIX4 ACPI Power Management"),
            0x7190 => Some("Intel 440BX/ZX/DX Host Bridge (VMware)"),
            0x7191 => Some("Intel 440BX/ZX/DX AGP Bridge"),
            0x29C0 => Some("Intel Q35 Express DRAM/Host Bridge"),
            0x2918 => Some("Intel 82801IB (ICH9) LPC Interface Controller"),
            0x2922 => Some("Intel 82801IR/IO/IH (ICH9) 6-Port SATA AHCI Controller"),
            0x2930 => Some("Intel 82801I (ICH9) SMBus Controller"),
            0x2934..=0x2939 => Some("Intel 82801I (ICH9) USB UHCI Controller"),
            0x293A | 0x293C => Some("Intel 82801I (ICH9) USB 2.0 EHCI Controller"),
            0x2668 => Some("Intel 82801FB/FBM (ICH6) High Definition Audio Controller"),
            0x293E => Some("Intel 82801I (ICH9) High Definition Audio Controller"),

            // Intel Ethernet NICs (e1000 / e1000e / I217 / I218 / I219 / I225 / I226)
            0x100E => Some("Intel 82540EM Gigabit Ethernet Controller (e1000)"),
            0x100F => Some("Intel 82545EM Gigabit Ethernet Controller (e1000)"),
            0x10D3 => Some("Intel 82574L Gigabit Ethernet Controller (e1000e)"),
            0x10EA | 0x10EF => Some("Intel 82577/82578 Gigabit Ethernet Controller (e1000e)"),
            0x1502 | 0x1503 => Some("Intel 82579LM/V Gigabit Ethernet Controller (e1000e)"),
            0x153A | 0x153B => Some("Intel I217-LM/V Gigabit Ethernet Controller"),
            0x1559 | 0x155A | 0x15A0..=0x15A3 => Some("Intel I218 Gigabit Ethernet Controller"),
            0x15B7 | 0x15B8 | 0x15BC | 0x15BE | 0x15D7 | 0x15D8 | 0x15E3 => {
                Some("Intel I219 Gigabit Ethernet Controller")
            }
            0x15F2 | 0x15F3 => Some("Intel I225-LM/V 2.5GbE Ethernet Controller"),
            0x125B | 0x125C => Some("Intel I226-LM/V 2.5GbE Ethernet Controller"),

            // Intel NVMe & Arc / UHD Graphics fallbacks
            0x0953 | 0xF1A5 | 0xF1A6 | 0xF1A8 => Some("Intel NVMe Express SSD Controller"),
            _ if class == 0x01 && subclass == 0x06 && prog_if == 0x01 => {
                Some("Intel SATA AHCI Controller")
            }
            _ if class == 0x01 && subclass == 0x08 && prog_if == 0x02 => {
                Some("Intel NVMe Express SSD Controller")
            }
            _ if class == 0x0C && subclass == 0x03 && prog_if == 0x30 => {
                Some("Intel USB 3.0+ xHCI Host Controller")
            }
            _ if class == 0x0C && subclass == 0x03 && prog_if == 0x20 => {
                Some("Intel USB 2.0 EHCI Host Controller")
            }
            _ if class == 0x04 && subclass == 0x03 => {
                Some("Intel High Definition Audio Controller")
            }
            _ if class == 0x03 => Some("Intel Integrated/Arc Graphics Adapter"),
            _ => None,
        },

        // ====================================================================
        // AMD (0x1022 — CPU Northbridge, FCH, AM4/AM5 Chipsets)
        // ====================================================================
        0x1022 => match device {
            // AMD Family 15h (Bulldozer/Piledriver FX) & 900-Series
            0x1600..=0x1605 => Some("AMD Family 15h (FX) Processor Northbridge / HyperTransport"),
            // AMD Hudson/Bolton FCH
            0x7800..=0x7805 => Some("AMD FCH SATA AHCI/RAID Controller"),
            0x7807..=0x7809 => Some("AMD FCH USB 2.0 EHCI/OHCI Controller"),
            0x780B => Some("AMD FCH SMBus Controller"),
            0x780D => Some("AMD FCH Azalia High Definition Audio Controller"),
            0x780E => Some("AMD FCH LPC Bridge"),
            0x7812 | 0x7814 => Some("AMD FCH USB 3.0 xHCI Host Controller"),
            // AMD AM4 / AM5 FCH (Promontory / Kern / Ryzen)
            0x7901 | 0x7904 => Some("AMD FCH SATA AHCI Controller (AM4/AM5)"),
            0x790B => Some("AMD FCH SMBus Controller (AM4/AM5)"),
            0x790E => Some("AMD FCH LPC Bridge (AM4/AM5)"),
            0x7914 => Some("AMD FCH USB 3.1 xHCI Host Controller (AM4/AM5)"),
            0x1450 | 0x1480 | 0x1630 => Some("AMD Ryzen (AM4 Zen 1-3) Root Complex"),
            0x14B5 | 0x14D8 | 0x14E8 => Some("AMD Ryzen (AM5 Zen 4-5) Root Complex"),
            0x1457 | 0x1487 | 0x15E3 => Some("AMD Ryzen Family High Definition Audio Controller"),
            0x145C | 0x149C | 0x15B6 | 0x15B7 | 0x1639 => {
                Some("AMD Ryzen USB 3.1/3.2 xHCI Host Controller")
            }
            // AMD 300/400/500/600/800-Series Desktop Chipsets (B350..X870)
            0x43B7 | 0x43B8 | 0x43B9 | 0x43BA => Some("AMD 300-Series Chipset Controller (AM4)"),
            0x43C6 | 0x43C7 | 0x43C8 => Some("AMD 400-Series Chipset Controller (AM4)"),
            0x43D0 | 0x43D1 | 0x43D5 | 0x43EB | 0x43EC | 0x43EE => {
                Some("AMD 500-Series Chipset Controller (AM4 B550/X570)")
            }
            0x43F4 | 0x43F5 | 0x43F7 | 0x43F8 => {
                Some("AMD 600/800-Series Chipset Controller (AM5 B650/X670/X870)")
            }
            _ => None,
        },

        // ====================================================================
        // AMD / ATI (0x1002 — 970/990FX Northbridge, SB950 Southbridge, Radeon GPUs)
        // ====================================================================
        0x1002 => match device {
            // AMD 900-Series (970 / 990X / 990FX) + SB7x0/SB8x0/SB950
            0x5A10 | 0x5A11 | 0x5A12 => Some("AMD RD990 / 990FX / 970 Northbridge Host Bridge"),
            0x5A14 => Some("AMD 990FX / 970 Chipset Host Bridge (RD990/RX980)"),
            0x5A16..=0x5A20 => Some("AMD 990FX / 970 PCIe Root Bridge"),
            0x4390..=0x4394 => Some("AMD SB7x0/SB8x0/SB950 SATA AHCI/RAID Controller"),
            0x4396 => Some("AMD SB7x0/SB8x0/SB950 USB 2.0 EHCI Controller"),
            0x4397..=0x4399 => Some("AMD SB7x0/SB8x0/SB950 USB OHCI Controller"),
            0x439D => Some("AMD SB7x0/SB8x0/SB950 LPC Host Controller (900-Series)"),
            0x4383 => Some("AMD SBx00/SB950 Azalia (Intel HDA) Audio Controller"),
            0x4385 => Some("AMD SBx00/SB950 SMBus Controller"),

            // AMD Radeon GPU generations
            0x67DF | 0x67EF | 0x67FF => Some("AMD Radeon RX 400/500 Series GPU (Polaris)"),
            0x731F | 0x7340 => Some("AMD Radeon RX 5000 Series GPU (RDNA 1)"),
            0x73BF | 0x73DF | 0x73FF | 0x743F => Some("AMD Radeon RX 6000 Series GPU (RDNA 2)"),
            0x744C | 0x747E | 0x7480 => Some("AMD Radeon RX 7000 Series GPU (RDNA 3)"),
            0x7550 => Some("AMD Radeon RX 9000 Series GPU (RDNA 4)"),
            _ if class == 0x03 => Some("AMD Radeon Graphics Adapter"),
            _ if class == 0x04 && subclass == 0x03 => Some("AMD Radeon HDMI/DP Audio Controller"),
            _ => None,
        },

        // ====================================================================
        // VMware Inc. (0x15AD)
        // ====================================================================
        0x15AD => match device {
            0x0405 => Some("VMware SVGA II Graphics Adapter"),
            0x0710 => Some("VMware Virtual SVGA Adapter"),
            0x0740 => Some("VMware Virtual Machine Communication Interface (VMCI)"),
            0x0770 => Some("VMware USB 2.0 EHCI Host Controller"),
            0x0774 => Some("VMware USB 1.1 UHCI Host Controller"),
            0x0778 => Some("VMware USB 3.0 xHCI Host Controller"),
            0x0779 => Some("VMware USB 3.1 xHCI Host Controller"),
            0x0790 => Some("VMware PCI-to-PCI Bridge"),
            0x07A0 => Some("VMware PCI Express Root Port"),
            0x07B0 => Some("VMware VMXNET3 Ethernet Controller"),
            0x07C0 => Some("VMware PVSCSI Paravirtual SCSI Controller"),
            0x07E0 => Some("VMware SATA AHCI Controller"),
            0x07F0 => Some("VMware NVMe SSD Controller"),
            0x0801 => Some("VMware Virtual Machine Interface"),
            0x1977 => Some("VMware HD Audio Controller"),
            _ => None,
        },

        // ====================================================================
        // NVIDIA Corporation (0x10DE)
        // ====================================================================
        0x10DE => match device {
            0x1B80 | 0x1B81 | 0x1C03 | 0x1C81 | 0x1C82 => {
                Some("NVIDIA GeForce GTX 10-Series GPU (Pascal)")
            }
            0x1E04 | 0x1E07 | 0x1E82 | 0x1E84 | 0x1F02 | 0x1F07 | 0x1F08 | 0x2182 | 0x2184 => {
                Some("NVIDIA GeForce GTX 16 / RTX 20-Series GPU (Turing)")
            }
            0x2204 | 0x2206 | 0x2208 | 0x2484 | 0x2486 | 0x2503 | 0x2504 => {
                Some("NVIDIA GeForce RTX 30-Series GPU (Ampere)")
            }
            0x2684 | 0x2704 | 0x2782 | 0x2786 | 0x2860 | 0x2882 => {
                Some("NVIDIA GeForce RTX 40-Series GPU (Ada Lovelace)")
            }
            0x2B85 | 0x2C02 | 0x2C05 => Some("NVIDIA GeForce RTX 50-Series GPU (Blackwell)"),
            _ if class == 0x03 => Some("NVIDIA GeForce / RTX PCIe Graphics Adapter"),
            _ if class == 0x04 && subclass == 0x03 => {
                Some("NVIDIA High Definition HDMI/DP Audio Controller")
            }
            _ if class == 0x0C && subclass == 0x03 => Some("NVIDIA USB Type-C xHCI Controller"),
            _ => None,
        },

        // ====================================================================
        // Realtek Semiconductor (0x10EC)
        // ====================================================================
        0x10EC => match device {
            0x8136 => Some("Realtek RTL810xE PCIe Fast Ethernet Controller"),
            0x8139 => Some("Realtek RTL8139 Fast Ethernet Controller"),
            0x8161 | 0x8168 => Some("Realtek RTL8111/8168/8411 PCIe Gigabit Ethernet Controller"),
            0x8169 => Some("Realtek RTL8169 PCI Gigabit Ethernet Controller"),
            0x8125 => Some("Realtek RTL8125 2.5GbE PCIe Ethernet Controller"),
            0x8126 => Some("Realtek RTL8126 5GbE PCIe Ethernet Controller"),
            0x8852 | 0xB852 | 0xC821 | 0xC822 => Some("Realtek PCIe Wireless Network Adapter"),
            _ => None,
        },

        // ====================================================================
        // QEMU / Bochs / VirtIO (0x1234, 0x1B36, 0x1AF4)
        // ====================================================================
        0x1234 => match device {
            0x1111 => Some("QEMU/Bochs BGA VGA Display Adapter"),
            _ => None,
        },
        0x1B36 => match device {
            0x0001 => Some("QEMU PCI-to-PCI Bridge"),
            0x000C => Some("QEMU PCIe Root Port"),
            0x000D => Some("QEMU PCIe USB 3.0 xHCI Host Controller"),
            0x0010 => Some("QEMU PCIe NVMe SSD Controller"),
            _ => None,
        },
        0x1AF4 => match device {
            0x1000 | 0x1041 => Some("VirtIO Network Controller"),
            0x1001 | 0x1042 => Some("VirtIO Block Storage Controller"),
            0x1004 | 0x1048 => Some("VirtIO SCSI Controller"),
            0x1050 => Some("VirtIO GPU Graphics Adapter"),
            0x1052 => Some("VirtIO Input Controller"),
            0x1059 => Some("VirtIO Sound Controller"),
            _ => None,
        },

        _ => None,
    }
}
