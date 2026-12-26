//! Signed A/B atomic auto-updater: pure Rust SHA-256, Ed25519 verification,
//! `.aupd` package parsing, and `BOOT.CFG` atomic slot rollback state machine.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{BootSlotConfig, UpdateManifest, UpdateStatus};
