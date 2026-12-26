//! Native storage drivers (SATA AHCI/SATAPI, NVMe, IDE/ATA/ATAPI) and GPT/MBR partition engine.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{BlockDevice, StorageBus, StorageDeviceInfo};
use drivers_platform as _;
use kernel_arch as _;
use kernel_mm as _;
