//! Virtual File System (VFS), journaled AstralisFS, FAT32 R/W + formatter,
//! ISO-9660 + Rock Ridge reader, and `/dev`, `/proc`, `/tmp` filesystems.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{BlockDevice, HalError};
