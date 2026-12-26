//! Signed A/B atomic auto-updater for Astralis OS:
//! - Pure Rust `no_std` SHA-256 & SHA-512 ([`sha`])
//! - Pure Rust `no_std` Ed25519 sign & verify ([`ed25519`])
//! - JSON / `key=value` release manifest parser & `.aupd` signed package format ([`bundle`])
//! - A/B atomic slot staging, confirmation, and bootloader watchdog rollback engine ([`manager`])

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod bundle;
pub mod ed25519;
pub mod manager;
pub mod sha;

pub use astralis_abi::{BootSlotConfig, UpdateManifest, UpdateStatus, SLOT_A, SLOT_B};

pub use bundle::{
    canonical_manifest_signing_bytes, compute_payload_sha256, parse_manifest, parse_manifest_bytes,
    parse_manifest_json, parse_manifest_kv, serialize_manifest_json, serialize_manifest_kv,
    sign_manifest, sign_manifest_for_payload, verify_manifest_signature, verify_payload_checksum,
    AupdPackage, BundleError, AUPD_FLAG_HAS_INITRD, AUPD_HEADER_SIZE, AUPD_MAGIC, AUPD_VERSION,
};
pub use ed25519::{
    dev_signing, public_key_from_seed, sign, verify, ASTRALIS_UPDATE_PUBKEY, PUBLIC_KEY_LEN,
    SEED_LEN, SIGNATURE_LEN,
};
pub use manager::{
    apply_verified_aupd, apply_verified_update, confirm_boot_for_slot, confirm_successful_boot,
    is_newer_version, parse_manifest_and_check, patch_bios_boot_header, simulate_boot_decision,
    simulate_boot_with_storage, BiosSlotUpdate, BootDecision, BootSlotStorage,
    MemoryBootSlotStorage, SemVer, SlotPayloadKind, SlotWriteLocation, UpdateError, UpdateManager,
    BIOS_BOOT_HEADER_MAGIC, BIOS_BOOT_HEADER_OFFSET, BIOS_PENDING_SLOT_NONE, DEFAULT_BOOT_ATTEMPTS,
    ESP_BOOT_CFG_PATH,
};
pub use sha::{
    ct_eq, from_hex, from_hex_fixed, sha256, sha256_hex, sha512, to_hex_lower, Sha256, Sha512,
    SHA256_LEN, SHA512_LEN,
};
