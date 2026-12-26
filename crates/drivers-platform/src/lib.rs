//! Platform drivers: ACPI (RSDP/XSDT/FADT/MADT/MCFG/HPET), PCIe ECAM + Legacy PCI,
//! Intel/AMD chipset database, CMOS RTC, PS/2 keyboard/mouse, VMware vmmouse, and USB xHCI/EHCI HID.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{InputEvent, PciDeviceSummary, SystemTime};
use kernel_arch as _;
use kernel_mm as _;
