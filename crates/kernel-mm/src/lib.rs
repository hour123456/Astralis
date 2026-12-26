//! Physical buddy frame allocator, 4-level x86-64 virtual memory manager (4 KiB / 2 MiB, PAT WC),
//! kernel heap allocator, and SMBIOS Type 16/17 DDR3/DDR4/DDR5 parser.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{MemoryDimmInfo, MemoryKind, MemoryRegion, MemoryStats};
use kernel_arch as _;
