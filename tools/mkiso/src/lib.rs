//! Astralis OS Hybrid Dual-Boot (Legacy BIOS + UEFI) ISO-9660 & `INITRD.IMG` Packaging Library.
//!
//! Modules:
//! - [`initrd`]: Alignment-safe `ASTRINIT` v1 binary archive builder and zero-copy reader (`INITRD.IMG`).
//! - [`sample_update`]: Ed25519-signed `v1.0.1` `.aupd` sample update bundle generator.
//! - [`esp`]: FATGEN103 / UEFI OVMF & VMware compliant FAT32 `EFIBOOT.IMG` generator.
//! - [`iso`]: Staging tree builder, `xorriso` dual El Torito BIOS+UEFI invocation, ISO-9660 LBA
//!   resolver, and post-ISO in-place Legacy BIOS `ASTB` header patcher.

pub mod esp;
pub mod initrd;
pub mod iso;
pub mod sample_update;
