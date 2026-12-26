//! UEFI-compliant FAT32 `EFIBOOT.IMG` generator using [`astralis_fs::fat32`].
//!
//! Produces a strictly FATGEN103-compliant FAT32 filesystem image (`>= 65,525` data clusters,
//! defaulting to 36 MiB with 512B sectors and 1 sector/cluster = ~72,562 clusters) so OVMF
//! `FatDxe`, VMware UEFI, and real UEFI firmware mount it without warnings.
//!
//! Populated files inside `EFIBOOT.IMG`:
//! - `/EFI/BOOT/BOOTX64.EFI`
//! - `/ASTRALIS/BOOT.CFG` (`boot_mode=live_installer`, `active_slot=A` (0), `slot_a_version=1.0.0`, `default_lang=ko`)
//! - `/ASTRALIS/SLOT_A/KERNEL.ELF`
//! - `/ASTRALIS/SLOT_A/INITRD.IMG`

use astralis_abi::{BootMode, BootSlotConfig, Language, SLOT_A};
use astralis_fs::fat32::{format_fat32, Fat32Bpb, Fat32Fs, FAT32_MIN_SPEC_CLUSTERS};
use astralis_fs::{FileSystem, MemoryBlockDevice};

/// Default `EFIBOOT.IMG` size in MiB (36 MiB = 73,728 512-byte sectors -> ~72,562 FAT32 clusters).
pub const DEFAULT_ESP_SIZE_MIB: usize = 36;

/// FAT32 sector size in bytes (required by UEFI ESP specification).
pub const ESP_SECTOR_SIZE: usize = 512;

/// 11-character FAT32 volume label for the Astralis Live UEFI ESP image.
pub const ESP_VOLUME_LABEL: &str = "ASTRALISESP";

/// Extra MiB headroom reserved for FAT tables, directories, and filesystem overhead.
const ESP_HEADROOM_BYTES: usize = 6 * 1024 * 1024;

/// Inputs required to construct the UEFI FAT32 `EFIBOOT.IMG`.
pub struct EspInputs<'a> {
    pub bootx64_efi: &'a [u8],
    pub kernel_elf: &'a [u8],
    pub initrd_img: &'a [u8],
    pub boot_cfg: &'a BootSlotConfig,
    /// Minimum image size in MiB (clamped to at least [`DEFAULT_ESP_SIZE_MIB`] for strict FAT32).
    pub min_size_mib: usize,
}

/// Generated UEFI FAT32 `EFIBOOT.IMG` image and layout summary.
#[derive(Debug, Clone)]
pub struct EspImage {
    pub bytes: Vec<u8>,
    pub bpb: Fat32Bpb,
    pub bootx64_lba: u64,
    pub kernel_lba: u64,
    pub initrd_lba: u64,
}

/// Returns the canonical Astralis Live/Installer `BOOT.CFG` configuration.
pub fn default_live_boot_cfg() -> BootSlotConfig {
    BootSlotConfig {
        active_slot: SLOT_A,
        pending_slot: None,
        boot_attempts: 0,
        slot_a_version: String::from("1.0.0"),
        slot_b_version: String::from("1.0.0"),
        boot_mode: BootMode::LiveInstaller,
        default_lang: Language::Korean,
    }
}

/// Computes an ISO-sector-aligned (2 MiB multiple) FAT32 image size in MiB guaranteed to fit
/// all payloads and satisfy Microsoft FATGEN103 (`>= 65,525` clusters).
pub fn compute_esp_size_mib(payload_bytes: usize, min_size_mib: usize) -> usize {
    let needed_bytes = payload_bytes.saturating_add(ESP_HEADROOM_BYTES);
    let needed_mib = needed_bytes.div_ceil(1024 * 1024);
    let base = needed_mib.max(min_size_mib).max(DEFAULT_ESP_SIZE_MIB);
    // Round up to an even MiB boundary (guaranteed multiple of 2048B ISO sectors).
    (base + 1) & !1
}

/// Builds a UEFI-compliant FAT32 `EFIBOOT.IMG` image containing `BOOTX64.EFI`, `BOOT.CFG`,
/// `SLOT_A/KERNEL.ELF`, and `SLOT_A/INITRD.IMG`.
pub fn build_efiboot_img(inputs: &EspInputs<'_>) -> Result<EspImage, String> {
    if inputs.bootx64_efi.is_empty() {
        return Err("BOOTX64.EFI payload is empty".to_string());
    }
    if inputs.kernel_elf.is_empty() {
        return Err("KERNEL.ELF payload is empty".to_string());
    }

    let boot_cfg_text = inputs.boot_cfg.serialize();
    let boot_cfg_bytes = boot_cfg_text.as_bytes();

    let total_payload = inputs
        .bootx64_efi
        .len()
        .saturating_add(inputs.kernel_elf.len())
        .saturating_add(inputs.initrd_img.len())
        .saturating_add(boot_cfg_bytes.len());

    let size_mib = compute_esp_size_mib(total_payload, inputs.min_size_mib);
    let total_bytes = size_mib
        .checked_mul(1024 * 1024)
        .ok_or_else(|| "EFIBOOT.IMG size overflow".to_string())?;
    let total_sectors = (total_bytes / ESP_SECTOR_SIZE) as u64;

    let mut dev = MemoryBlockDevice::new(total_sectors, ESP_SECTOR_SIZE);
    let bpb = format_fat32(&mut dev, ESP_VOLUME_LABEL)
        .map_err(|e| format!("format_fat32 failed for {size_mib} MiB EFIBOOT.IMG: {e}"))?;

    if bpb.cluster_count() < FAT32_MIN_SPEC_CLUSTERS {
        return Err(format!(
            "EFIBOOT.IMG has only {} clusters (< FAT32 spec minimum {})",
            bpb.cluster_count(),
            FAT32_MIN_SPEC_CLUSTERS
        ));
    }

    let mut fs = Fat32Fs::mount(dev)
        .map_err(|e| format!("Fat32Fs::mount failed on freshly formatted EFIBOOT.IMG: {e}"))?;

    fs.create_dir_all("/EFI/BOOT")
        .map_err(|e| format!("failed to create /EFI/BOOT in EFIBOOT.IMG: {e}"))?;
    fs.create_dir_all("/ASTRALIS/SLOT_A")
        .map_err(|e| format!("failed to create /ASTRALIS/SLOT_A in EFIBOOT.IMG: {e}"))?;

    let bootx64_lba = fs
        .write_file_contiguous("/EFI/BOOT/BOOTX64.EFI", inputs.bootx64_efi)
        .map_err(|e| format!("failed to write /EFI/BOOT/BOOTX64.EFI: {e}"))?;

    fs.write_file("/ASTRALIS/BOOT.CFG", boot_cfg_bytes)
        .map_err(|e| format!("failed to write /ASTRALIS/BOOT.CFG: {e}"))?;

    let kernel_lba = fs
        .write_file_contiguous("/ASTRALIS/SLOT_A/KERNEL.ELF", inputs.kernel_elf)
        .map_err(|e| format!("failed to write /ASTRALIS/SLOT_A/KERNEL.ELF: {e}"))?;

    let initrd_lba = if !inputs.initrd_img.is_empty() {
        fs.write_file_contiguous("/ASTRALIS/SLOT_A/INITRD.IMG", inputs.initrd_img)
            .map_err(|e| format!("failed to write /ASTRALIS/SLOT_A/INITRD.IMG: {e}"))?
    } else {
        fs.write_file("/ASTRALIS/SLOT_A/INITRD.IMG", &[])
            .map_err(|e| format!("failed to write empty /ASTRALIS/SLOT_A/INITRD.IMG: {e}"))?;
        0
    };

    fs.sync()
        .map_err(|e| format!("failed to sync EFIBOOT.IMG: {e}"))?;

    let bytes = fs.into_device().into_bytes();
    debug_assert_eq!(bytes.len(), total_bytes);
    debug_assert_eq!(bytes.len() % 2048, 0);

    Ok(EspImage {
        bytes,
        bpb,
        bootx64_lba,
        kernel_lba,
        initrd_lba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn efiboot_fat32_generation_readback_and_mdir_verification() {
        let fake_efi = b"MZ\x90\x00astralis-uefi-test-bootloader-payload".repeat(256);
        let fake_kernel = b"\x7fELF\x02\x01\x01\x00astralis-kernel-test-payload".repeat(512);
        let fake_initrd = b"ASTRINIT\x01\x00\x00\x00\x00\x00\x00\x00".repeat(128);
        let boot_cfg = default_live_boot_cfg();

        let esp = build_efiboot_img(&EspInputs {
            bootx64_efi: &fake_efi,
            kernel_elf: &fake_kernel,
            initrd_img: &fake_initrd,
            boot_cfg: &boot_cfg,
            min_size_mib: DEFAULT_ESP_SIZE_MIB,
        })
        .expect("EFIBOOT.IMG should build");

        assert_eq!(esp.bytes.len(), DEFAULT_ESP_SIZE_MIB * 1024 * 1024);
        assert!(
            esp.bpb.cluster_count() >= FAT32_MIN_SPEC_CLUSTERS,
            "strict FAT32 requires >= {} clusters, got {}",
            FAT32_MIN_SPEC_CLUSTERS,
            esp.bpb.cluster_count()
        );
        assert_eq!(esp.bpb.bytes_per_sector, 512);
        assert_eq!(esp.bpb.sectors_per_cluster, 1);
        assert_eq!(esp.bpb.label_str(), ESP_VOLUME_LABEL);
        assert!(esp.bootx64_lba >= esp.bpb.first_data_sector());
        assert!(esp.kernel_lba >= esp.bpb.first_data_sector());
        assert!(esp.initrd_lba >= esp.bpb.first_data_sector());

        // Remount via Fat32Fs and verify exact byte-for-byte read-back.
        let dev = MemoryBlockDevice::from_bytes(esp.bytes.clone(), ESP_SECTOR_SIZE);
        let mut fs = Fat32Fs::mount(dev).expect("remount EFIBOOT.IMG");

        assert_eq!(fs.read_file("/EFI/BOOT/BOOTX64.EFI").unwrap(), fake_efi);
        assert_eq!(fs.read_file("/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap(), fake_kernel);
        assert_eq!(fs.read_file("/ASTRALIS/SLOT_A/INITRD.IMG").unwrap(), fake_initrd);

        let cfg_raw = fs.read_file("/ASTRALIS/BOOT.CFG").unwrap();
        let cfg_text = std::str::from_utf8(&cfg_raw).unwrap();
        let parsed_cfg = BootSlotConfig::parse(cfg_text).expect("BOOT.CFG must parse");
        assert_eq!(parsed_cfg, boot_cfg);
        assert_eq!(parsed_cfg.boot_mode, BootMode::LiveInstaller);
        assert_eq!(parsed_cfg.active_slot, SLOT_A);
        assert_eq!(parsed_cfg.slot_a_version, "1.0.0");
        assert_eq!(parsed_cfg.default_lang, Language::Korean);

        // If `mdir` (mtools) is available on the host, independently validate FAT32 compliance.
        if let Ok(mdir_check) = Command::new("mdir").arg("--version").output() {
            if mdir_check.status.success() {
                let tmp_path = std::env::temp_dir().join(format!(
                    "astralis-efiboot-test-{}.img",
                    std::process::id()
                ));
                std::fs::write(&tmp_path, &esp.bytes).expect("write temp efiboot.img");
                let out = Command::new("mdir")
                    .args(["-i", tmp_path.to_str().unwrap(), "-/", "::"])
                    .output()
                    .expect("run mdir");
                let _ = std::fs::remove_file(&tmp_path);

                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    out.status.success(),
                    "mdir failed on EFIBOOT.IMG:\nstdout:\n{stdout}\nstderr:\n{stderr}"
                );
                assert!(stdout.contains("BOOTX64  EFI"), "missing BOOTX64.EFI in mdir:\n{stdout}");
                assert!(stdout.contains("BOOT     CFG"), "missing BOOT.CFG in mdir:\n{stdout}");
                assert!(stdout.contains("KERNEL   ELF"), "missing KERNEL.ELF in mdir:\n{stdout}");
                assert!(stdout.contains("INITRD   IMG"), "missing INITRD.IMG in mdir:\n{stdout}");
            }
        }
    }
}
