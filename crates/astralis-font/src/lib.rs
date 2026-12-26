//! Anti-aliased Korean/English bitmap font atlas reader (`.afnt`) for Astralis OS.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::Language;

/// Magic header bytes for Astralis baked font atlas files (`.afnt`).
pub const AFNT_MAGIC: [u8; 4] = *b"AFNT";
