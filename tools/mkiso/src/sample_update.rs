//! Cryptographically signed `v1.0.1` `.aupd` sample update bundle generator.
//!
//! Uses [`astralis_updater::bundle::AupdPackage::build_signed`] and
//! [`astralis_updater::ed25519::dev_signing::ASTRALIS_DEV_SIGNING_SEED`] so the generated
//! `.aupd` package verifies cleanly against the kernel's embedded
//! [`astralis_updater::ed25519::ASTRALIS_UPDATE_PUBKEY`] in both online HTTP and offline
//! ISO/initrd A/B auto-update tests.

use astralis_abi::UpdateManifest;
use astralis_updater::bundle::AupdPackage;
use astralis_updater::ed25519::dev_signing::ASTRALIS_DEV_SIGNING_SEED;
use astralis_updater::ed25519::ASTRALIS_UPDATE_PUBKEY;
use astralis_updater::sha::sha256_hex;

/// Target semantic version of the embedded sample update package.
pub const SAMPLE_UPDATE_VERSION: &str = "1.0.1";
/// Release channel recorded in the sample update manifest.
pub const SAMPLE_UPDATE_CHANNEL: &str = "stable";
/// Release date recorded in the sample update manifest.
pub const SAMPLE_UPDATE_DATE: &str = "2026-12-26";
/// Minimum compatible installed version for the sample update.
pub const SAMPLE_UPDATE_MIN_COMPAT: &str = "1.0.0";
/// Canonical Rock Ridge lowercase filename inside ISO `/ASTRALIS/UPDATES/`.
pub const SAMPLE_UPDATE_ISO_FILENAME: &str = "astralis-1.0.1.aupd";
/// ISO-9660 uppercase alias filename inside ISO `/ASTRALIS/UPDATES/`.
pub const SAMPLE_UPDATE_ISO_FILENAME_UPPER: &str = "ASTRALIS_1_0_1.AUPD";
/// Canonical relative path inside `INITRD.IMG`.
pub const SAMPLE_UPDATE_INITRD_PATH: &str = "payload/update_v1.0.1.aupd";

/// Generated and self-verified `.aupd` update bundle with metadata.
#[derive(Debug, Clone)]
pub struct SampleUpdateBundle {
    /// Complete signed `.aupd` v1 binary container bytes.
    pub bytes: Vec<u8>,
    /// Verified manifest extracted back from the signed `.aupd` container.
    pub manifest: UpdateManifest,
    /// Lowercase hex SHA-256 digest of the entire `.aupd` file.
    pub package_sha256_hex: String,
}

/// Constructs the unsigned bilingual (Korean + English) `v1.0.1` sample release manifest.
pub fn default_sample_manifest() -> UpdateManifest {
    UpdateManifest {
        version: SAMPLE_UPDATE_VERSION.to_string(),
        channel: SAMPLE_UPDATE_CHANNEL.to_string(),
        release_date: SAMPLE_UPDATE_DATE.to_string(),
        release_notes_ko: String::from(
            "Astralis OS 1.0.1 보안 및 안정성 업데이트\n\
             - Aero Glass 합성기 블러 파이프라인 및 한글 2벌식 입력기 응답성 개선\n\
             - A/B 원자적 슬롯 업데이트 및 부트로더 워치독 자동 복구 검증 강화\n\
             - NVMe/AHCI/VirtIO 스토리지 및 e1000/VirtIO-Net 드라이버 안정화",
        ),
        release_notes_en: String::from(
            "Astralis OS 1.0.1 Security & Stability Update\n\
             - Improved Aero Glass compositor blur pipeline and Korean 2-Beolsik IME latency\n\
             - Hardened A/B atomic slot staging and bootloader watchdog rollback verification\n\
             - Stabilized NVMe/AHCI/VirtIO storage and e1000/VirtIO-Net network drivers",
        ),
        package_url: format!(
            "https://updates.astralis.os/releases/{SAMPLE_UPDATE_VERSION}/{SAMPLE_UPDATE_ISO_FILENAME}"
        ),
        package_size: 0,
        sha256_hex: String::new(),
        signature_hex: String::new(),
        min_compatible_version: SAMPLE_UPDATE_MIN_COMPAT.to_string(),
    }
}

/// Builds and immediately self-verifies a signed `v1.0.1` `.aupd` update bundle embedding `kernel_elf`.
pub fn generate_sample_update(kernel_elf: &[u8]) -> Result<SampleUpdateBundle, String> {
    if kernel_elf.is_empty() {
        return Err("cannot generate .aupd update bundle from empty KERNEL.ELF".to_string());
    }

    let template = default_sample_manifest();
    let bytes = AupdPackage::build_signed(&ASTRALIS_DEV_SIGNING_SEED, &template, kernel_elf, None);

    // Self-verify against the production/dev embedded public key before shipping.
    let manifest = AupdPackage::parse_and_verify(&bytes, &ASTRALIS_UPDATE_PUBKEY)
        .map_err(|e| format!("generated .aupd failed self-verification: {e}"))?
        .manifest;

    let package_sha256_hex = sha256_hex(&bytes);
    Ok(SampleUpdateBundle {
        bytes,
        manifest,
        package_sha256_hex,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use astralis_updater::bundle::{BundleError, AUPD_MAGIC, AUPD_VERSION};
    use astralis_updater::sha::sha256;

    #[test]
    fn sample_update_v1_0_1_builds_and_verifies_against_embedded_pubkey() {
        let fake_kernel = b"\x7fELF\x02\x01\x01\x00astralis-kernel-1.0.1-test-payload";
        let bundle = generate_sample_update(fake_kernel).expect("sample update should build");

        assert_eq!(&bundle.bytes[0..4], &AUPD_MAGIC);

        let parsed = AupdPackage::parse_and_verify(&bundle.bytes, &ASTRALIS_UPDATE_PUBKEY)
            .expect("sample update must verify with ASTRALIS_UPDATE_PUBKEY");

        assert_eq!(parsed.version, AUPD_VERSION);
        assert_eq!(parsed.manifest.version, "1.0.1");
        assert_eq!(parsed.manifest.channel, "stable");
        assert_eq!(parsed.manifest.min_compatible_version, "1.0.0");
        assert!(parsed.manifest.release_notes_ko.contains("Astralis OS 1.0.1"));
        assert!(parsed.manifest.release_notes_ko.contains("한글"));
        assert!(parsed.manifest.release_notes_en.contains("Aero Glass"));
        assert_eq!(parsed.kernel, fake_kernel);
        assert!(parsed.initrd.is_none());
        assert_eq!(parsed.kernel_sha256, sha256(fake_kernel));
        assert_eq!(bundle.package_sha256_hex.len(), 64);

        // Confirm tampering with even 1 bit is rejected.
        let mut tampered = bundle.bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(
            AupdPackage::parse_and_verify(&tampered, &ASTRALIS_UPDATE_PUBKEY).unwrap_err(),
            BundleError::ChecksumMismatch {
                component: "kernel"
            }
        );
    }

    #[test]
    fn sample_update_rejects_empty_kernel() {
        assert!(generate_sample_update(&[]).is_err());
    }
}
