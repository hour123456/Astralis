//! Windows-style Astralis OS full disk installer wizard (language, license, disk/partition,
//! GPT+FAT32+AstralisFS formatting, payload copy, UEFI+BIOS dual bootloader installation, and OOBE).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use aero_wm as _;
pub use astralis_abi::{BootMode, Language, SystemAction};
use astralis_font as _;
use astralis_fs as _;
use drivers_storage as _;
