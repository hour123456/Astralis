//! Windows Vista / Windows 7 Aero Glass Style Bare-Metal OS Installer (`AeroInstaller`)
//! and Real Dual-Boot (UEFI + Legacy BIOS) Disk Installation Engine for Astralis OS.
//!
//! Zero external crate dependencies; `#![cfg_attr(not(test), no_std)]` compatible for both
//! bare-metal `x86_64-unknown-none` kernels and Linux host integration tests.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod engine;
pub mod wizard;

pub use astralis_abi::{
    AeroThemeColor, BlockDevice, BootFirmware, BootMode, BootSlotConfig, InputEvent, KeyCode,
    Language, StorageBus, StorageDeviceInfo, SystemAction,
};

pub use engine::{
    extract_initrd_file, install_to_disk, parse_theme_config_key, patch_bios_stage_for_disk,
    theme_config_key, write_oobe_config_to_disk, BiosStageDiskParams, InstallConfig, InstallError,
    InstallPayload, InstallProgress, InstallReport, InstallStage, AMBR_OFF_STAGE2_LBA,
    AMBR_OFF_STAGE2_SECTORS, ASTB_OFF_ACTIVE_SLOT, ASTB_OFF_BOOT_ATTEMPTS, ASTB_OFF_BOOT_MODE,
    ASTB_OFF_MAGIC, ASTB_OFF_PENDING_SLOT, ASTB_OFF_SECTOR_SIZE, ASTB_OFF_SLOT_A_INITRD_BYTES,
    ASTB_OFF_SLOT_A_INITRD_LBA, ASTB_OFF_SLOT_A_KERNEL_BYTES, ASTB_OFF_SLOT_A_KERNEL_LBA,
    ASTB_OFF_VERSION, ASTRALIS_OS_VERSION, BIOS_BOOT_HEADER_MAGIC, BIOS_BOOT_HEADER_OFFSET,
    BIOS_BOOT_HEADER_SIZE, BIOS_BOOT_HEADER_VERSION, PENDING_SLOT_NONE, SECTOR_SIZE,
};
pub use wizard::{format_capacity, AeroInstaller, InstallerAction, InstallerStep, OobeField};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use aero_wm::{alpha_of, Canvas};
    use astralis_abi::{
        Modifiers, MouseButtons, ELF64_HEADER_SIZE, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC, EM_X86_64,
        ET_EXEC, EV_CURRENT, SLOT_A,
    };
    use astralis_font::FontRenderer;
    use astralis_fs::astralisfs::AstralisFs;
    use astralis_fs::fat32::{Fat32Fs, FAT32_MIN_SPEC_CLUSTERS};
    use astralis_fs::vfs::FileSystem;
    use drivers_storage::partition::{
        parse_partitions, verify_gpt_consistency, BorrowedBlockDevice, PartitionBlockDevice,
        PartitionKind, MBR_AMBR_MAGIC, MBR_AMBR_OFFSET,
    };
    use drivers_storage::MemBlockDevice;

    // ------------------------------------------------------------------------
    // Synthetic Realistic Stubs (ELF64, mbr.bin, bios_stage.bin, ASTRINIT)
    // ------------------------------------------------------------------------

    fn make_stub_elf64(size: usize) -> Vec<u8> {
        let len = size.max(ELF64_HEADER_SIZE + 64);
        let mut buf = vec![0u8; len];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = EV_CURRENT;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        buf[20..24].copy_from_slice(&(EV_CURRENT as u32).to_le_bytes());
        buf[24..32].copy_from_slice(&0xFFFF_FFFF_8000_1000u64.to_le_bytes());
        for (i, b) in buf[64..].iter_mut().enumerate() {
            *b = ((i * 53 + 19) & 0xFF) as u8;
        }
        buf
    }

    fn make_stub_mbr_bin() -> [u8; 512] {
        let mut mbr = [0u8; 512];
        // Realistic 16-bit Real Mode prologue bytes (`cli; xor ax, ax; mov ds, ax`).
        mbr[0..6].copy_from_slice(&[0xFA, 0x31, 0xC0, 0x8E, 0xD8, 0xBC]);
        for i in 6..MBR_AMBR_OFFSET {
            mbr[i] = ((i * 7 + 3) & 0xFF) as u8;
        }
        // `AMBR` header at 0x01A8 with initial default stage2_lba=34, stage2_sectors=64.
        mbr[MBR_AMBR_OFFSET..MBR_AMBR_OFFSET + 4].copy_from_slice(&MBR_AMBR_MAGIC);
        mbr[AMBR_OFF_STAGE2_LBA..AMBR_OFF_STAGE2_LBA + 8].copy_from_slice(&34u64.to_le_bytes());
        mbr[AMBR_OFF_STAGE2_SECTORS..AMBR_OFF_STAGE2_SECTORS + 2]
            .copy_from_slice(&64u16.to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        mbr
    }

    fn make_stub_bios_stage_bin(size: usize) -> Vec<u8> {
        let len = size.max(128);
        let mut buf = vec![0u8; len];
        // 8-byte jump stub before offset 0x0008.
        buf[0..8].copy_from_slice(&[0xEA, 0x44, 0x7C, 0x00, 0x00, 0x90, 0x90, 0x90]);
        // `ASTB` v1 header at 0x0008 (initially formatted for ISO sector_size=2048, LiveInstaller=1).
        buf[ASTB_OFF_MAGIC..ASTB_OFF_MAGIC + 4].copy_from_slice(&BIOS_BOOT_HEADER_MAGIC);
        buf[ASTB_OFF_VERSION..ASTB_OFF_VERSION + 2]
            .copy_from_slice(&BIOS_BOOT_HEADER_VERSION.to_le_bytes());
        buf[ASTB_OFF_SECTOR_SIZE..ASTB_OFF_SECTOR_SIZE + 2].copy_from_slice(&2048u16.to_le_bytes());
        buf[ASTB_OFF_BOOT_MODE] = BootMode::LiveInstaller as u8;
        buf[ASTB_OFF_ACTIVE_SLOT] = SLOT_A;
        buf[ASTB_OFF_PENDING_SLOT] = PENDING_SLOT_NONE;
        buf[ASTB_OFF_BOOT_ATTEMPTS] = 0;
        for (i, b) in buf[0x44..].iter_mut().enumerate() {
            *b = ((i * 29 + 7) & 0xFF) as u8;
        }
        buf
    }

    fn build_astrinit_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let header_size = 16usize;
        let entry_size = 80usize;
        let mut cursor = header_size + files.len() * entry_size;
        let mut offsets = Vec::with_capacity(files.len());
        for &(_, data) in files {
            offsets.push(cursor);
            let padded = (data.len() + 7) & !7;
            cursor += padded;
        }

        let mut out = vec![0u8; cursor];
        out[0..8].copy_from_slice(b"ASTRINIT");
        out[8..12].copy_from_slice(&1u32.to_le_bytes());
        out[12..16].copy_from_slice(&(files.len() as u32).to_le_bytes());

        for (i, &(name, data)) in files.iter().enumerate() {
            let base = header_size + i * entry_size;
            let nb = name.as_bytes();
            assert!(nb.len() <= 64);
            out[base..base + nb.len()].copy_from_slice(nb);
            out[base + 64..base + 72].copy_from_slice(&(offsets[i] as u64).to_le_bytes());
            out[base + 72..base + 80].copy_from_slice(&(data.len() as u64).to_le_bytes());
            out[offsets[i]..offsets[i] + data.len()].copy_from_slice(data);
        }
        out
    }

    fn sample_disks() -> Vec<StorageDeviceInfo> {
        vec![
            StorageDeviceInfo {
                id: 0,
                name: String::from("sr0"),
                model: String::from("QEMU DVD-ROM"),
                serial: String::from("QM00001"),
                bus: StorageBus::Satapi,
                sector_size: 2048,
                total_sectors: 32_768,
                read_only: true,
                removable: true,
                is_ssd: false,
                link_speed: String::from("SATA 1.5 Gbps"),
            },
            StorageDeviceInfo {
                id: 1,
                name: String::from("nvme0n1"),
                model: String::from("Samsung 990 PRO NVMe"),
                serial: String::from("S6Z1NX001"),
                bus: StorageBus::Nvme,
                sector_size: 512,
                total_sectors: 40 * 1024 * 2048, // 40 GiB
                read_only: false,
                removable: false,
                is_ssd: true,
                link_speed: String::from("PCIe 4.0 x4"),
            },
            StorageDeviceInfo {
                id: 2,
                name: String::from("sda"),
                model: String::from("QEMU HARDDISK SATA3"),
                serial: String::from("QM00002"),
                bus: StorageBus::AhciSata,
                sector_size: 512,
                total_sectors: 128 * 2048, // 128 MiB
                read_only: false,
                removable: false,
                is_ssd: false,
                link_speed: String::from("SATA 6.0 Gbps"),
            },
        ]
    }

    // ------------------------------------------------------------------------
    // 1. Full End-to-End 128 MiB Dual-Boot Disk Installation Test
    // ------------------------------------------------------------------------

    #[test]
    fn full_end_to_end_128mib_dual_boot_disk_install_and_verify() {
        // 128 MiB virtual disk (262,144 x 512B sectors -> full 64 MiB FAT32 ESP + ~63 MiB AstralisFS Root!)
        let mut disk = MemBlockDevice::new_512(128 * 2048);

        let uefi_stub: Vec<u8> = (0..18_432usize).map(|i| ((i * 17 + 5) & 0xFF) as u8).collect();
        let mbr_stub = make_stub_mbr_bin();
        // Deliberately non-512B-multiple size (11,300 bytes -> 23 sectors) to verify ceil & zero-padding!
        let bios_stage_stub = make_stub_bios_stage_bin(11_300);
        let kernel_stub = make_stub_elf64(42_777);
        let sample_aupd: Vec<u8> = (0..6_543usize).map(|i| ((i * 97 + 13) & 0xFF) as u8).collect();

        // Pack payload files inside a genuine `ASTRINIT` v1 INITRD.IMG and extract via `from_initrd_and_kernel`!
        let initrd_stub = build_astrinit_archive(&[
            ("payload/BOOTX64.EFI", &uefi_stub),
            ("payload/mbr.bin", &mbr_stub),
            ("payload/bios_stage.bin", &bios_stage_stub),
            ("payload/update_v1.0.1.aupd", &sample_aupd),
            ("etc/version.txt", b"1.0.0\n"),
        ]);

        let payload = InstallPayload::from_initrd_and_kernel(&kernel_stub, &initrd_stub)
            .expect("InstallPayload::from_initrd_and_kernel should extract all entries");
        assert_eq!(payload.uefi_bootloader, uefi_stub.as_slice());
        assert_eq!(payload.bios_mbr, mbr_stub.as_slice());
        assert_eq!(payload.bios_stage, bios_stage_stub.as_slice());
        assert_eq!(payload.sample_update_aupd, Some(sample_aupd.as_slice()));

        let cfg = InstallConfig::default();
        let mut progress_log = Vec::new();
        let report = install_to_disk(&mut disk, &payload, &cfg, &mut |p| {
            assert!(!p.detail_kr.is_empty());
            assert!(!p.detail_en.is_empty());
            progress_log.push(p);
        })
        .expect("128 MiB dual-boot installation must succeed");

        // Verify progress callbacks monotonically reached 100% and visited every stage.
        assert!(progress_log.len() >= 10);
        for win in progress_log.windows(2) {
            assert!(
                win[1].percent >= win[0].percent,
                "progress regressed: {} -> {}",
                win[0].percent,
                win[1].percent
            );
        }
        assert_eq!(progress_log.last().unwrap().percent, 100);
        assert_eq!(progress_log.last().unwrap().stage, InstallStage::Completed);

        // Verify InstallReport metadata & flags.
        assert!(report.gpt_verified);
        assert!(report.bios_header_verified);
        assert!(report.kernel_lba_verified);
        assert!(report.sample_update_installed);
        assert_eq!(report.bios_boot_lba, 34);
        assert_eq!(report.bios_stage_sectors, 23); // ceil(11300 / 512) == 23
        assert_eq!(report.esp_start_lba, 2048);
        assert_eq!(report.esp_sectors, 64 * 2048);
        assert_eq!(report.kernel_bytes, kernel_stub.len() as u32);
        assert_eq!(report.initrd_bytes, initrd_stub.len() as u32);
        assert_eq!(
            report.kernel_disk_lba,
            report.esp_start_lba + report.kernel_esp_rel_lba
        );
        assert_eq!(
            report.initrd_disk_lba,
            report.esp_start_lba + report.initrd_esp_rel_lba
        );

        // 1. Verify GPT Primary & Backup CRC32 consistency and all 3 GPT partitions.
        let (p_gpt, b_gpt) = verify_gpt_consistency(&mut disk).expect("GPT CRC32 valid");
        assert_eq!(p_gpt.disk_guid, b_gpt.disk_guid);
        let parts = parse_partitions(&mut disk);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].kind, PartitionKind::BiosBoot);
        assert_eq!(parts[0].start_lba, 34);
        assert_eq!(parts[1].kind, PartitionKind::EfiSystem);
        assert_eq!(parts[1].start_lba, 2048);
        assert_eq!(parts[2].kind, PartitionKind::AstralisRoot);

        // 2. Verify LBA 0 Protective MBR boot code, AMBR fields, 0xEE entry, and 0x55AA.
        let mut lba0 = [0u8; 512];
        disk.read_sectors(0, &mut lba0).unwrap();
        assert_eq!(&lba0[0..6], &mbr_stub[0..6]);
        assert_eq!(&lba0[MBR_AMBR_OFFSET..MBR_AMBR_OFFSET + 4], &MBR_AMBR_MAGIC);
        assert_eq!(
            u64::from_le_bytes(lba0[AMBR_OFF_STAGE2_LBA..AMBR_OFF_STAGE2_LBA + 8].try_into().unwrap()),
            34
        );
        assert_eq!(
            u16::from_le_bytes(
                lba0[AMBR_OFF_STAGE2_SECTORS..AMBR_OFF_STAGE2_SECTORS + 2]
                    .try_into()
                    .unwrap()
            ),
            23
        );
        assert_eq!(lba0[0x1BE + 4], 0xEE);
        assert_eq!(&lba0[510..512], &[0x55, 0xAA]);

        // 3. Verify LBA 34 patched `ASTB` header AND exact raw disk bytes at `slot_a_kernel_lba` & `slot_a_initrd_lba`!
        let mut lba34 = [0u8; 512];
        disk.read_sectors(34, &mut lba34).unwrap();
        assert_eq!(&lba34[ASTB_OFF_MAGIC..ASTB_OFF_MAGIC + 4], b"ASTB");
        assert_eq!(
            u16::from_le_bytes(lba34[ASTB_OFF_SECTOR_SIZE..ASTB_OFF_SECTOR_SIZE + 2].try_into().unwrap()),
            512
        );
        assert_eq!(lba34[ASTB_OFF_BOOT_MODE], BootMode::InstalledDisk as u8);
        assert_eq!(lba34[ASTB_OFF_ACTIVE_SLOT], SLOT_A);
        assert_eq!(lba34[ASTB_OFF_PENDING_SLOT], PENDING_SLOT_NONE);
        assert_eq!(lba34[ASTB_OFF_BOOT_ATTEMPTS], 0);
        let astb_k_lba = u64::from_le_bytes(
            lba34[ASTB_OFF_SLOT_A_KERNEL_LBA..ASTB_OFF_SLOT_A_KERNEL_LBA + 8]
                .try_into()
                .unwrap(),
        );
        let astb_k_len = u32::from_le_bytes(
            lba34[ASTB_OFF_SLOT_A_KERNEL_BYTES..ASTB_OFF_SLOT_A_KERNEL_BYTES + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        let astb_i_lba = u64::from_le_bytes(
            lba34[ASTB_OFF_SLOT_A_INITRD_LBA..ASTB_OFF_SLOT_A_INITRD_LBA + 8]
                .try_into()
                .unwrap(),
        );
        let astb_i_len = u32::from_le_bytes(
            lba34[ASTB_OFF_SLOT_A_INITRD_BYTES..ASTB_OFF_SLOT_A_INITRD_BYTES + 4]
                .try_into()
                .unwrap(),
        ) as usize;

        assert_eq!(astb_k_lba, report.kernel_disk_lba);
        assert_eq!(astb_k_len, kernel_stub.len());
        assert_eq!(astb_i_lba, report.initrd_disk_lba);
        assert_eq!(astb_i_len, initrd_stub.len());

        // Exact byte-for-byte match across the ENTIRE contiguous KERNEL.ELF & INITRD.IMG on raw disk!
        let raw_bytes = disk.as_bytes();
        let k_off = (astb_k_lba as usize) * 512;
        assert_eq!(&raw_bytes[k_off..k_off + astb_k_len], kernel_stub.as_slice());
        let i_off = (astb_i_lba as usize) * 512;
        assert_eq!(&raw_bytes[i_off..i_off + astb_i_len], initrd_stub.as_slice());

        // 4. Mount FAT32 ESP and verify all UEFI + A/B files & FATGEN103 compliance!
        {
            let esp_dev =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &parts[1]).unwrap();
            let mut esp_fs = Fat32Fs::mount(esp_dev).expect("mount FAT32 ESP");
            assert!(esp_fs.bpb().cluster_count() >= FAT32_MIN_SPEC_CLUSTERS);
            assert_eq!(esp_fs.bpb().label_str(), "ASTRALISESP");
            assert_eq!(esp_fs.read_file("/EFI/BOOT/BOOTX64.EFI").unwrap(), uefi_stub);
            assert_eq!(
                esp_fs.read_file("/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap(),
                kernel_stub
            );
            assert_eq!(
                esp_fs.read_file("/ASTRALIS/SLOT_A/INITRD.IMG").unwrap(),
                initrd_stub
            );
            assert!(esp_fs.is_file_contiguous("/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap());
            assert!(esp_fs.is_file_contiguous("/ASTRALIS/SLOT_A/INITRD.IMG").unwrap());
            assert!(esp_fs.stat("/ASTRALIS/SLOT_B").unwrap().is_dir);

            let boot_cfg_bytes = esp_fs.read_file("/ASTRALIS/BOOT.CFG").unwrap();
            let boot_cfg = BootSlotConfig::parse(core::str::from_utf8(&boot_cfg_bytes).unwrap())
                .expect("BOOT.CFG must parse cleanly");
            assert_eq!(boot_cfg.boot_mode, BootMode::InstalledDisk);
            assert_eq!(boot_cfg.active_slot, SLOT_A);
            assert_eq!(boot_cfg.pending_slot, None);
            assert_eq!(boot_cfg.boot_attempts, 0);
            assert_eq!(boot_cfg.slot_a_version, "1.0.0");
            assert_eq!(boot_cfg.default_lang, Language::Korean);
        }

        // 5. Mount AstralisFS Root Partition and verify every system file & welcome guide!
        {
            let root_dev =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &parts[2]).unwrap();
            let mut root_fs = AstralisFs::mount(root_dev).expect("mount AstralisFS root");
            assert_eq!(root_fs.superblock().label_str(), "AstralisOS");
            assert_eq!(root_fs.replayed_transactions(), 0);

            for dir in [
                "/system",
                "/apps",
                "/etc",
                "/users",
                "/users/user",
                "/users/user/Desktop",
                "/users/user/Documents",
                "/var",
                "/var/log",
                "/updates",
            ] {
                assert!(root_fs.stat(dir).unwrap().is_dir, "missing dir {dir}");
            }

            let os_release = String::from_utf8(root_fs.read_file("/etc/os-release").unwrap()).unwrap();
            assert!(os_release.contains("NAME=\"Astralis OS\""));
            assert!(os_release.contains("VERSION=\"1.0.0\""));
            assert!(os_release.contains("ARCH=\"x86_64\""));

            let hostname = String::from_utf8(root_fs.read_file("/etc/hostname").unwrap()).unwrap();
            assert_eq!(hostname, "ASTRALIS-PC\n");

            let user_cfg = String::from_utf8(root_fs.read_file("/etc/user.cfg").unwrap()).unwrap();
            assert!(user_cfg.contains("username=user\n"));
            assert!(user_cfg.contains("hostname=ASTRALIS-PC\n"));
            assert!(user_cfg.contains("lang=ko\n"));

            let theme_cfg = String::from_utf8(root_fs.read_file("/etc/theme.cfg").unwrap()).unwrap();
            assert!(theme_cfg.contains("theme=sky\n"));
            assert!(theme_cfg.contains("blur=6\n"));
            assert!(theme_cfg.contains("opacity=185\n"));

            let update_cfg = String::from_utf8(root_fs.read_file("/etc/update.cfg").unwrap()).unwrap();
            assert!(update_cfg.contains("auto_update=true\n"));
            assert!(update_cfg.contains("channel=stable\n"));
            assert!(update_cfg.contains("url=http://10.0.2.2:8080/manifest.json\n"));

            let kr_welcome =
                String::from_utf8(root_fs.read_file("/users/user/Documents/환영합니다.txt").unwrap())
                    .unwrap();
            assert!(kr_welcome.contains("Astralis OS 1.0"));
            assert!(kr_welcome.contains("user"));

            let en_welcome =
                String::from_utf8(root_fs.read_file("/users/user/Documents/Welcome.txt").unwrap())
                    .unwrap();
            assert!(en_welcome.contains("Welcome to Astralis OS 1.0"));

            assert_eq!(
                root_fs.read_file("/updates/astralis-1.0.1.aupd").unwrap(),
                sample_aupd
            );
        }

        // 6. Post-install OOBE config persistence (`write_oobe_config_to_disk`) with Korean username!
        let oobe_cfg = InstallConfig {
            language: Language::English,
            timezone: String::from("UTC"),
            username: String::from("아스트랄"),
            hostname: String::from("AERO-BOX"),
            theme: AeroThemeColor::Emerald,
            auto_update: false,
        };
        write_oobe_config_to_disk(&mut disk, &oobe_cfg).expect("OOBE config update must succeed");

        {
            let esp_dev =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &parts[1]).unwrap();
            let mut esp_fs = Fat32Fs::mount(esp_dev).unwrap();
            let cfg_txt = String::from_utf8(esp_fs.read_file("/ASTRALIS/BOOT.CFG").unwrap()).unwrap();
            let parsed = BootSlotConfig::parse(&cfg_txt).unwrap();
            assert_eq!(parsed.default_lang, Language::English);
            assert_eq!(parsed.boot_mode, BootMode::InstalledDisk);
        }
        {
            let root_dev =
                PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &parts[2]).unwrap();
            let mut root_fs = AstralisFs::mount(root_dev).unwrap();
            let user_cfg = String::from_utf8(root_fs.read_file("/etc/user.cfg").unwrap()).unwrap();
            assert!(user_cfg.contains("username=아스트랄\n"));
            assert!(user_cfg.contains("hostname=AERO-BOX\n"));
            assert!(user_cfg.contains("lang=en\n"));
            let theme_cfg = String::from_utf8(root_fs.read_file("/etc/theme.cfg").unwrap()).unwrap();
            assert!(theme_cfg.contains("theme=emerald\n"));
            let update_cfg = String::from_utf8(root_fs.read_file("/etc/update.cfg").unwrap()).unwrap();
            assert!(update_cfg.contains("auto_update=false\n"));
            assert!(root_fs.exists("/users/아스트랄/Documents/환영합니다.txt"));
            assert!(root_fs.exists("/users/아스트랄/Documents/Welcome.txt"));
        }
    }

    // ------------------------------------------------------------------------
    // 2. Engine Validation & Error Handling Tests
    // ------------------------------------------------------------------------

    #[test]
    fn install_engine_rejects_invalid_disks_and_payloads() {
        let uefi = vec![0x4Du8, 0x5A, 0x90, 0x00];
        let mbr = make_stub_mbr_bin();
        let stage = make_stub_bios_stage_bin(1024);
        let kernel = make_stub_elf64(4096);
        let initrd = build_astrinit_archive(&[("etc/version.txt", b"1.0.0\n")]);

        let valid_payload = InstallPayload {
            uefi_bootloader: &uefi,
            bios_mbr: &mbr,
            bios_stage: &stage,
            kernel_elf: &kernel,
            initrd_img: &initrd,
            sample_update_aupd: None,
        };
        let cfg = InstallConfig::default();

        // Read-only disk rejected.
        let mut ro_disk = MemBlockDevice::new_512(48 * 2048).with_read_only(true);
        assert_eq!(
            install_to_disk(&mut ro_disk, &valid_payload, &cfg, &mut |_| {}),
            Err(InstallError::ReadOnlyDisk)
        );

        // Non-512B sector size rejected.
        let mut iso_disk = MemBlockDevice::new(1024, 2048);
        assert_eq!(
            install_to_disk(&mut iso_disk, &valid_payload, &cfg, &mut |_| {}),
            Err(InstallError::UnsupportedSectorSize(2048))
        );

        // Missing AMBR magic rejected.
        let mut disk = MemBlockDevice::new_512(48 * 2048);
        let bad_mbr = [0u8; 512];
        let mut p_bad_mbr = valid_payload;
        p_bad_mbr.bios_mbr = &bad_mbr;
        assert_eq!(
            install_to_disk(&mut disk, &p_bad_mbr, &cfg, &mut |_| {}),
            Err(InstallError::InvalidBiosMbr)
        );

        // Missing ASTB magic rejected.
        let bad_stage = vec![0u8; 512];
        let mut p_bad_stage = valid_payload;
        p_bad_stage.bios_stage = &bad_stage;
        assert_eq!(
            install_to_disk(&mut disk, &p_bad_stage, &cfg, &mut |_| {}),
            Err(InstallError::InvalidBiosStageHeader)
        );

        // Empty kernel rejected.
        let mut p_empty_k = valid_payload;
        p_empty_k.kernel_elf = &[];
        assert!(matches!(
            install_to_disk(&mut disk, &p_empty_k, &cfg, &mut |_| {}),
            Err(InstallError::InvalidPayload(_))
        ));

        // Theme config key roundtrip.
        for theme in AeroThemeColor::ALL {
            assert_eq!(parse_theme_config_key(theme_config_key(theme)), Some(theme));
        }
    }

    // ------------------------------------------------------------------------
    // 3. Wizard UI State Machine, Keyboard, Mouse, HangulIme & Theme Preview Tests
    // ------------------------------------------------------------------------

    #[test]
    fn wizard_state_machine_full_flow_keyboard_ime_and_live_theme_preview() {
        let mut wiz = AeroInstaller::new(1280, 800, BootFirmware::Uefi, sample_disks());
        assert_eq!(wiz.step(), &InstallerStep::Splash);
        // Should automatically skip optical `sr0` and pick writable `nvme0n1` (index 1)!
        assert_eq!(wiz.selected_disk(), Some(1));

        // 1. Splash auto-advances via ticks to Language.
        for t in 0..50u64 {
            let act = wiz.handle_input(InputEvent::Tick { uptime_ms: t * 40 });
            assert_eq!(act, InstallerAction::None);
        }
        assert_eq!(wiz.step(), &InstallerStep::Language);

        // 2. Language step: ArrowRight switches to English, ArrowLeft back to Korean, Enter -> Welcome.
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::ArrowRight,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.language(), Language::English);
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::ArrowLeft,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.language(), Language::Korean);
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::ArrowDown,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.config().timezone, "UTC");
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::ArrowUp,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.config().timezone, "Asia/Seoul (KST)");
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.step(), &InstallerStep::Welcome);

        // 3. Welcome step: Space launches Live Desktop, Enter advances to License.
        assert_eq!(
            wiz.handle_input(InputEvent::KeyDown {
                code: KeyCode::Space,
                ch: Some(' '),
                modifiers: Modifiers::default(),
            }),
            InstallerAction::EnterLiveDesktop
        );
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.step(), &InstallerStep::License);

        // 4. License step: Enter blocked before accepting, Space accepts, Enter -> DiskSelect.
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.step(), &InstallerStep::License);
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Space,
            ch: Some(' '),
            modifiers: Modifiers::default(),
        });
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.step(), &InstallerStep::DiskSelect);

        // 5. DiskSelect: ArrowDown selects `sda` (index 2), Enter emits BeginDiskInstall!
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::ArrowDown,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.selected_disk(), Some(2));
        let start_act = wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert!(matches!(
            start_act,
            InstallerAction::BeginDiskInstall { disk_index: 2, .. }
        ));
        assert_eq!(wiz.step(), &InstallerStep::Installing);

        // 6. Installing: update progress + verify error path & retry + success transition to Oobe!
        wiz.update_install_progress(InstallProgress::new(
            48,
            InstallStage::CopyingBootAndKernel,
            "커널 복사 중...",
            "Copying kernel...",
        ));
        assert_eq!(wiz.install_progress().percent, 48);

        wiz.on_install_finished(Err(String::from("simulated disk I/O error")));
        assert!(matches!(wiz.step(), InstallerStep::Error(_)));
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.step(), &InstallerStep::DiskSelect);

        // Re-enter Installing and finish cleanly via real InstallReport.
        let mut tmp_disk = MemBlockDevice::new_512(48 * 2048);
        let uefi = vec![0x4Du8, 0x5A, 0x90, 0x00];
        let mbr = make_stub_mbr_bin();
        let stage = make_stub_bios_stage_bin(1024);
        let kernel = make_stub_elf64(4096);
        let initrd = build_astrinit_archive(&[("etc/version.txt", b"1.0.0\n")]);
        let payload = InstallPayload {
            uefi_bootloader: &uefi,
            bios_mbr: &mbr,
            bios_stage: &stage,
            kernel_elf: &kernel,
            initrd_img: &initrd,
            sample_update_aupd: None,
        };
        let report = install_to_disk(&mut tmp_disk, &payload, wiz.config(), &mut |_| {}).unwrap();
        wiz.set_step(InstallerStep::Installing);
        wiz.on_install_finished(Ok(report));
        assert_eq!(wiz.step(), &InstallerStep::Oobe);
        assert!(wiz.install_report().is_some());

        // 7. OOBE: clear default "user", type Korean "한글" via HangulIme, Tab to hostname, switch theme live!
        wiz.config_mut().username.clear();
        for ch in "gksrmf".chars() {
            wiz.handle_input(InputEvent::KeyDown {
                code: KeyCode::A,
                ch: Some(ch),
                modifiers: Modifiers::default(),
            });
        }
        assert_eq!(wiz.ime().composing_char(), Some('글'));
        // Tab flushes composing '글' into username and switches focus to Hostname!
        wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Tab,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert_eq!(wiz.config().username, "한글");
        assert_eq!(wiz.oobe_focus(), OobeField::Hostname);

        // Live theme switch changes rendered wallpaper & glass pixels immediately.
        let font = FontRenderer::fallback();
        let mut fb_sky = vec![0u32; 640 * 480];
        let mut fb_ruby = vec![0u32; 640 * 480];
        wiz.set_theme(AeroThemeColor::Sky);
        wiz.render(&mut fb_sky, 640, 480, &font);
        wiz.set_theme(AeroThemeColor::Ruby);
        wiz.render(&mut fb_ruby, 640, 480, &font);
        assert_ne!(fb_sky, fb_ruby, "live theme preview must change rendered Aero pixels");

        // Finish OOBE -> emits SaveOobeConfig and transitions to Complete!
        let oobe_act = wiz.handle_input(InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: None,
            modifiers: Modifiers::default(),
        });
        assert!(matches!(
            oobe_act,
            InstallerAction::SaveOobeConfig(ref c)
                if c.username == "한글" && c.theme == AeroThemeColor::Ruby
        ));
        assert_eq!(wiz.step(), &InstallerStep::Complete);

        // 8. Complete: Enter emits Reboot, Escape emits EnterLiveDesktop.
        assert_eq!(
            wiz.handle_input(InputEvent::KeyDown {
                code: KeyCode::Enter,
                ch: None,
                modifiers: Modifiers::default(),
            }),
            InstallerAction::Reboot
        );
        assert_eq!(
            wiz.handle_input(InputEvent::KeyDown {
                code: KeyCode::Escape,
                ch: None,
                modifiers: Modifiers::default(),
            }),
            InstallerAction::EnterLiveDesktop
        );
    }

    // ------------------------------------------------------------------------
    // 4. Exhaustive 1280x800 Rendering Test Across ALL Steps in KR & EN
    // ------------------------------------------------------------------------

    #[test]
    fn wizard_renders_every_step_at_1280x800_in_korean_and_english_without_panic() {
        let w = 1280u32;
        let h = 800u32;
        let mut fb = vec![0u32; (w * h) as usize];
        let font = FontRenderer::fallback();

        let steps = [
            InstallerStep::Splash,
            InstallerStep::Language,
            InstallerStep::Welcome,
            InstallerStep::License,
            InstallerStep::DiskSelect,
            InstallerStep::Installing,
            InstallerStep::Oobe,
            InstallerStep::Complete,
            InstallerStep::Error(String::from("디스크 쓰기 오류 / Simulated disk write failure")),
        ];

        for &lang in &[Language::Korean, Language::English] {
            let fw = if lang == Language::Korean {
                BootFirmware::Uefi
            } else {
                BootFirmware::LegacyBios
            };
            let mut wiz = AeroInstaller::new(w, h, fw, sample_disks()).with_language(lang);

            let mut prev_checksum = 0u64;
            for (idx, step) in steps.iter().enumerate() {
                wiz.set_step(step.clone());
                if matches!(step, InstallerStep::Installing) {
                    wiz.update_install_progress(InstallProgress::new(
                        66,
                        InstallStage::ConfiguringDualBoot,
                        "BIOS/UEFI 듀얼 부트 설정 중...",
                        "Configuring BIOS/UEFI dual boot...",
                    ));
                }
                if matches!(step, InstallerStep::Oobe) {
                    // Simulate active Korean IME preedit syllable during render.
                    wiz.handle_input(InputEvent::KeyDown {
                        code: KeyCode::G,
                        ch: Some('g'),
                        modifiers: Modifiers::default(),
                    });
                    wiz.handle_input(InputEvent::KeyDown {
                        code: KeyCode::K,
                        ch: Some('k'),
                        modifiers: Modifiers::default(),
                    });
                }

                // Move mouse cursor across screen and render full 1280x800 frame!
                wiz.handle_input(InputEvent::MouseMove {
                    x: 400 + (idx as i32) * 35,
                    y: 300 + (idx as i32) * 18,
                    dx: 0,
                    dy: 0,
                    absolute: true,
                });
                wiz.render(&mut fb, w, h, &font);

                // Every pixel must remain opaque 0xFF with non-trivial visual content.
                assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
                let csum: u64 = fb
                    .iter()
                    .step_by(97)
                    .fold(0u64, |acc, &px| acc.wrapping_mul(131).wrapping_add(px as u64));
                assert_ne!(csum, 0, "rendered empty frame for step {:?}", step);
                if idx > 0 {
                    assert_ne!(
                        csum, prev_checksum,
                        "expected distinct rendered pixels for step {:?}",
                        step
                    );
                }
                prev_checksum = csum;
            }

            // Also verify DiskSelect empty/no-disk warning state renders cleanly!
            wiz.set_disks(Vec::new());
            wiz.set_step(InstallerStep::DiskSelect);
            assert_eq!(wiz.selected_disk(), None);
            wiz.render(&mut fb, w, h, &font);
            assert!(fb.iter().all(|&px| alpha_of(px) == 0xFF));
        }

        // Verify mouse press/release on Splash skips to Language, and render_to_canvas works cleanly.
        let mut wiz2 = AeroInstaller::new(800, 600, BootFirmware::Uefi, Vec::new());
        wiz2.handle_input(InputEvent::MouseButton {
            buttons: MouseButtons {
                left: true,
                right: false,
                middle: false,
            },
            x: 400,
            y: 300,
        });
        assert_eq!(wiz2.step(), &InstallerStep::Language);
        let mut small_fb = vec![0u32; 800 * 600];
        let mut canvas = Canvas::from_tight(&mut small_fb, 800, 600);
        wiz2.render_to_canvas(&mut canvas, &font);
        assert!(small_fb.iter().all(|&px| alpha_of(px) == 0xFF));
    }

    #[test]
    fn install_on_dirty_disk_without_initrd_or_sample_update_succeeds_cleanly() {
        // Pre-fill entire 48 MiB disk with 0xCC garbage to simulate an existing partitioned drive.
        let mut disk = MemBlockDevice::new_512(48 * 2048);
        disk.as_bytes_mut().fill(0xCC);

        let uefi = vec![0x4Du8, 0x5A, 0x90, 0x00, 0x03, 0x00];
        let mbr = make_stub_mbr_bin();
        let stage = make_stub_bios_stage_bin(2048);
        let kernel = make_stub_elf64(8192);

        let payload = InstallPayload {
            uefi_bootloader: &uefi,
            bios_mbr: &mbr,
            bios_stage: &stage,
            kernel_elf: &kernel,
            initrd_img: &[],
            sample_update_aupd: None,
        };
        let cfg = InstallConfig {
            language: Language::English,
            username: String::from("alice"),
            hostname: String::from("ASTRALIS-DEV"),
            theme: AeroThemeColor::Aurora,
            auto_update: false,
            ..InstallConfig::default()
        };

        let report = install_to_disk(&mut disk, &payload, &cfg, &mut |_| {})
            .expect("dirty-disk install without initrd must succeed");
        assert!(!report.sample_update_installed);
        assert_eq!(report.initrd_bytes, 0);
        assert_eq!(report.initrd_disk_lba, 0);
        assert_eq!(report.bios_stage_sectors, 4);
        assert!(report.gpt_verified && report.bios_header_verified && report.kernel_lba_verified);

        let parts = parse_partitions(&mut disk);
        let root_dev =
            PartitionBlockDevice::from_entry(BorrowedBlockDevice(&mut disk), &parts[2]).unwrap();
        let mut root_fs = AstralisFs::mount(root_dev).unwrap();
        assert!(!root_fs.exists("/updates/astralis-1.0.1.aupd"));
        assert!(root_fs.exists("/users/alice/Documents/Welcome.txt"));
        let theme_cfg = String::from_utf8(root_fs.read_file("/etc/theme.cfg").unwrap()).unwrap();
        assert!(theme_cfg.contains("theme=aurora\n"));
    }
}
