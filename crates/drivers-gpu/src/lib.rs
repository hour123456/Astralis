//! Native GPU and display drivers: UEFI GOP / Legacy VBE + PAT WC, VMware SVGA II (`15AD:0405`),
//! Bochs/QEMU BGA (`1234:1111`), and NVIDIA/AMD/Intel PCIe device modules.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{DirtyRect, DisplayAdapter, DisplayMode, GpuDeviceInfo};
use drivers_platform as _;
use kernel_arch as _;
use kernel_mm as _;
