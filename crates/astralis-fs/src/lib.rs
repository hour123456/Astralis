//! Virtual File System (VFS), journaled AstralisFS, FAT32 R/W + formatter,
//! ISO-9660 + Rock Ridge reader, and `/dev`, `/proc`, `/tmp` filesystems.
//!
//! Zero external crate dependencies; supports both bare-metal `x86_64-unknown-none`
//! (`no_std` + `alloc`) and host unit test builds.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod astralisfs;
pub mod crc32;
pub mod fat32;
pub mod iso9660;
pub mod memfs;
pub mod vfs;

pub use astralis_abi::{BlockDevice, HalError};

pub use astralisfs::{
    format_astralisfs, AstralisFs, Extent, Superblock, ASTRALIS_BLOCK_SIZE, MIN_VOLUME_BLOCKS,
    SUPERBLOCK_MAGIC, SUPERBLOCK_VERSION,
};
pub use crc32::{crc32, Crc32};
pub use fat32::{format_fat32, Fat32Bpb, Fat32Fs, FAT32_MIN_SPEC_CLUSTERS};
pub use iso9660::{Iso9660Fs, ISO_SECTOR_SIZE};
pub use memfs::{DynamicReader, DynamicWriter, MemFs, MemoryBlockDevice};
pub use vfs::{
    normalize_path, path_components, split_parent_name, validate_entry_name, DirEntry, FileSystem,
    FsError, FsStats, Vfs, MOUNT_BOOT, MOUNT_CDROM, MOUNT_DEV, MOUNT_PROC, MOUNT_ROOT, MOUNT_TMP,
};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU64, Ordering};

    // ========================================================================
    // CRC-32 Verification
    // ========================================================================

    #[test]
    fn crc32_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let mut h = Crc32::new();
        h.update(b"1234");
        h.update(b"56789");
        assert_eq!(h.finalize(), 0xCBF4_3926);
    }

    // ========================================================================
    // Path Normalization Tests
    // ========================================================================

    #[test]
    fn vfs_path_normalization_edge_cases() {
        assert_eq!(normalize_path("/").unwrap(), "/");
        assert_eq!(normalize_path("").unwrap(), "/");
        assert_eq!(normalize_path("///").unwrap(), "/");
        assert_eq!(normalize_path("/.").unwrap(), "/");
        assert_eq!(normalize_path("/..").unwrap(), "/");
        assert_eq!(normalize_path("/a/b/../../..").unwrap(), "/");
        assert_eq!(normalize_path("a/./b/../c/").unwrap(), "/a/c");
        assert_eq!(
            normalize_path("///boot//EFI/./BOOT/../BOOT/BOOTX64.EFI").unwrap(),
            "/boot/EFI/BOOT/BOOTX64.EFI"
        );
        assert_eq!(
            normalize_path("/bad\0path").unwrap_err(),
            FsError::InvalidPath
        );
        assert_eq!(
            split_parent_name("/boot/KERNEL.ELF").unwrap(),
            (String::from("/boot"), String::from("KERNEL.ELF"))
        );
        assert_eq!(
            split_parent_name("/top").unwrap(),
            (String::from("/"), String::from("top"))
        );
        assert_eq!(split_parent_name("/").unwrap_err(), FsError::InvalidPath);
    }

    // ========================================================================
    // AstralisFS Tests (CRUD, Overwrite, Append, Fragmented Extents, WAL Crash)
    // ========================================================================

    #[test]
    fn astralisfs_full_crud_overwrite_append_remove_rename() {
        // 512 blocks = 2 MiB (4096 * 512 bytes = 4096 sectors of 512B).
        let dev = MemoryBlockDevice::new(512 * 8, 512);
        let mut fs = AstralisFs::format(dev, "AstralisRoot").expect("format AstralisFS");

        assert_eq!(fs.superblock().magic, SUPERBLOCK_MAGIC);
        assert_eq!(fs.superblock().version, SUPERBLOCK_VERSION);
        assert_eq!(fs.superblock().block_size as usize, ASTRALIS_BLOCK_SIZE);
        assert_eq!(fs.superblock().label_str(), "AstralisRoot");
        assert_eq!(fs.replayed_transactions(), 0);

        // Nested directory creation
        fs.create_dir("/etc").unwrap();
        fs.create_dir("/etc/astralis").unwrap();
        fs.create_dir_all("/home/user/docs").unwrap();
        assert_eq!(fs.create_dir("/etc").unwrap_err(), FsError::AlreadyExists);

        // Create files (including Korean UTF-8 filename & multi-block payload)
        let cfg = b"theme=sky\nlang=ko\n";
        fs.write_file("/etc/astralis/system.cfg", cfg).unwrap();

        let big_payload: Vec<u8> = (0..18_500usize).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
        fs.write_file("/home/user/docs/큰파일.bin", &big_payload)
            .unwrap();

        assert_eq!(fs.read_file("/etc/astralis/system.cfg").unwrap(), cfg);
        assert_eq!(
            fs.read_file("/home/user/docs/큰파일.bin").unwrap(),
            big_payload
        );

        // Overwrite with smaller payload -> free blocks increase
        let free_before_shrink = fs.superblock().free_blocks;
        fs.write_file("/home/user/docs/큰파일.bin", b"tiny").unwrap();
        assert_eq!(fs.read_file("/home/user/docs/큰파일.bin").unwrap(), b"tiny");
        assert!(fs.superblock().free_blocks > free_before_shrink);

        // Append across multiple block boundaries
        let chunk_a = vec![0xAAu8; 5000];
        let chunk_b = vec![0xBBu8; 4100];
        fs.append_file("/home/user/docs/큰파일.bin", &chunk_a)
            .unwrap();
        fs.append_file("/home/user/docs/큰파일.bin", &chunk_b)
            .unwrap();
        let mut expected = b"tiny".to_vec();
        expected.extend_from_slice(&chunk_a);
        expected.extend_from_slice(&chunk_b);
        assert_eq!(
            fs.read_file("/home/user/docs/큰파일.bin").unwrap(),
            expected
        );

        // Rename within same directory and across directories
        fs.rename("/home/user/docs/큰파일.bin", "/home/user/docs/renamed.bin")
            .unwrap();
        assert_eq!(
            fs.read_file("/home/user/docs/큰파일.bin").unwrap_err(),
            FsError::NotFound
        );
        fs.rename("/home/user/docs/renamed.bin", "/etc/moved.bin")
            .unwrap();
        assert_eq!(fs.read_file("/etc/moved.bin").unwrap(), expected);

        // Reject moving directory into itself
        assert_eq!(
            fs.rename("/home", "/home/user/sub").unwrap_err(),
            FsError::InvalidPath
        );

        // Non-empty dir removal rejected
        assert_eq!(
            fs.remove("/etc").unwrap_err(),
            FsError::DirectoryNotEmpty
        );

        // Remove files and empty dirs
        fs.remove("/home/user/docs").unwrap();
        fs.remove("/home/user").unwrap();
        fs.remove("/home").unwrap();

        // Remount and verify byte-for-byte persistence
        let dev = fs.into_device();
        let mut remounted = AstralisFs::mount(dev).expect("remount AstralisFS");
        assert_eq!(remounted.replayed_transactions(), 0);
        assert_eq!(remounted.read_file("/etc/moved.bin").unwrap(), expected);
        assert_eq!(
            remounted.read_file("/etc/astralis/system.cfg").unwrap(),
            cfg
        );
        assert_eq!(remounted.stat("/home").unwrap_err(), FsError::NotFound);

        let root_entries = remounted.read_dir("/").unwrap();
        assert_eq!(root_entries.len(), 1);
        assert_eq!(root_entries[0].name, "etc");
        assert!(root_entries[0].is_dir);
    }

    #[test]
    fn astralisfs_multi_extent_and_indirect_extent_blocks() {
        let dev = MemoryBlockDevice::new(512 * 8, 512);
        let mut fs = AstralisFs::format(dev, "Extents").unwrap();

        // Create 32 single-block files to fragment free space when alternating ones are deleted.
        let one_blk = vec![0x5Au8; ASTRALIS_BLOCK_SIZE];
        for i in 0..32u32 {
            let name = alloc::format!("/f{:02}.dat", i);
            fs.write_file(&name, &one_blk).unwrap();
        }
        // Delete even files to create 16 isolated 1-block holes (> 12 direct extents!).
        for i in (0..32u32).step_by(2) {
            let name = alloc::format!("/f{:02}.dat", i);
            fs.remove(&name).unwrap();
        }

        // Write a 20-block file that spans > 12 fragmented extents -> exercises indirect extent block!
        let fragmented_data: Vec<u8> = (0..(20 * ASTRALIS_BLOCK_SIZE))
            .map(|i| ((i * 131 + 7) & 0xFF) as u8)
            .collect();
        fs.write_file("/fragmented.bin", &fragmented_data).unwrap();
        assert_eq!(fs.read_file("/fragmented.bin").unwrap(), fragmented_data);

        // Remount and verify exact byte-for-byte read back
        let dev = fs.into_device();
        let mut remounted = AstralisFs::mount(dev).unwrap();
        assert_eq!(
            remounted.read_file("/fragmented.bin").unwrap(),
            fragmented_data
        );

        // Remove the multi-extent file and verify space is cleanly reclaimed
        let free_before = remounted.superblock().free_blocks;
        remounted.remove("/fragmented.bin").unwrap();
        // Freed 20 data blocks + 1 indirect extent block = 21 blocks!
        assert!(remounted.superblock().free_blocks >= free_before + 21);
    }

    /// Fault-injecting BlockDevice wrapper to simulate real power-loss crash scenarios
    /// at exact flush/write boundaries during AstralisFS WAL transactions.
    struct CrashSimDevice {
        inner: MemoryBlockDevice,
        /// When `Some(n)`, silently drop writes once `write_ops >= n` (simulating instant power loss).
        cut_after_writes: Option<usize>,
        /// When `Some(n)`, silently drop writes once `flush_ops >= n`.
        cut_after_flushes: Option<usize>,
        write_ops: usize,
        flush_ops: usize,
        power_lost: bool,
    }

    impl CrashSimDevice {
        fn new(inner: MemoryBlockDevice) -> Self {
            Self {
                inner,
                cut_after_writes: None,
                cut_after_flushes: None,
                write_ops: 0,
                flush_ops: 0,
                power_lost: false,
            }
        }

        fn arm_cut_after_flushes(&mut self, flushes: usize) {
            self.write_ops = 0;
            self.flush_ops = 0;
            self.power_lost = false;
            self.cut_after_writes = None;
            self.cut_after_flushes = Some(flushes);
        }

        fn arm_cut_after_writes(&mut self, writes: usize) {
            self.write_ops = 0;
            self.flush_ops = 0;
            self.power_lost = false;
            self.cut_after_flushes = None;
            self.cut_after_writes = Some(writes);
        }
    }

    impl BlockDevice for CrashSimDevice {
        fn info(&self) -> astralis_abi::StorageDeviceInfo {
            self.inner.info()
        }

        fn sector_size(&self) -> usize {
            self.inner.sector_size()
        }

        fn sector_count(&self) -> u64 {
            self.inner.sector_count()
        }

        fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
            self.inner.read_sectors(lba, buf)
        }

        fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
            if self.power_lost {
                return Ok(());
            }
            if let Some(limit) = self.cut_after_writes {
                if self.write_ops >= limit {
                    self.power_lost = true;
                    return Ok(());
                }
            }
            if let Some(flimit) = self.cut_after_flushes {
                if self.flush_ops >= flimit {
                    self.power_lost = true;
                    return Ok(());
                }
            }
            self.write_ops += 1;
            self.inner.write_sectors(lba, buf)
        }

        fn flush(&mut self) -> Result<(), HalError> {
            if !self.power_lost {
                self.flush_ops += 1;
            }
            Ok(())
        }
    }

    #[test]
    fn astralisfs_journal_replay_committed_and_uncommitted_crashes() {
        // Setup initial committed filesystem state.
        let base_dev = MemoryBlockDevice::new(256 * 8, 512);
        let mut fs = AstralisFs::format(base_dev, "CrashTest").unwrap();
        fs.create_dir("/data").unwrap();
        fs.write_file("/data/original.txt", b"version-1-committed")
            .unwrap();
        let clean_disk = fs.into_device();

        // ------------------------------------------------------------------
        // Scenario 1: Committed-but-Uncheckpointed crash!
        // During write_file():
        //   flush 1 = ordered file data blocks written
        //   flush 2 = WAL Descriptor + Data + Commit block written (COMMIT POINT!)
        //   <POWER CUT BEFORE CHECKPOINT WRITES TO HOME BLOCKS!>
        // ------------------------------------------------------------------
        {
            let mut armed = CrashSimDevice::new(clean_disk.clone());
            armed.arm_cut_after_flushes(2);
            let mut fs = AstralisFs::mount(armed).unwrap();
            // Mounting did 0 flushes; now write_file triggers flush 1 (data) + flush 2 (WAL commit),
            // then power is cut so home blocks & journal header are NOT updated!
            let payload = b"version-2-recovered-from-wal-journal!";
            fs.write_file("/data/new_after_crash.txt", payload).unwrap();
            let crashed_disk = fs.into_device().inner;

            // Verify on remount: WAL replay automatically recovers the committed transaction!
            let mut recovered = AstralisFs::mount(crashed_disk).expect("WAL recovery mount");
            assert_eq!(recovered.replayed_transactions(), 1);
            assert_eq!(
                recovered.read_file("/data/original.txt").unwrap(),
                b"version-1-committed"
            );
            assert_eq!(
                recovered.read_file("/data/new_after_crash.txt").unwrap(),
                payload
            );

            // Second remount must be idempotent (0 transactions replayed).
            let disk2 = recovered.into_device();
            let mut remounted = AstralisFs::mount(disk2).unwrap();
            assert_eq!(remounted.replayed_transactions(), 0);
            assert_eq!(
                remounted.read_file("/data/new_after_crash.txt").unwrap(),
                payload
            );
        }

        // ------------------------------------------------------------------
        // Scenario 2: Uncommitted / Torn journal write!
        // Cut power after only 3 block writes (data block + journal descriptor + 1 logged block,
        // BEFORE Commit block is written!).
        // ------------------------------------------------------------------
        {
            let mut armed = CrashSimDevice::new(clean_disk.clone());
            armed.arm_cut_after_writes(3);
            let mut fs = AstralisFs::mount(armed).unwrap();
            fs.write_file("/data/original.txt", b"torn-overwrite-must-not-apply")
                .unwrap();
            let torn_disk = fs.into_device().inner;

            // Remount must ignore uncommitted transaction and preserve original file intact!
            let mut recovered = AstralisFs::mount(torn_disk).expect("mount after torn tx");
            assert_eq!(recovered.replayed_transactions(), 0);
            assert_eq!(
                recovered.read_file("/data/original.txt").unwrap(),
                b"version-1-committed"
            );
        }

        // ------------------------------------------------------------------
        // Scenario 3: Corrupt primary Superblock (Block 0) -> Backup Superblock (Block 1) fallback!
        // ------------------------------------------------------------------
        {
            let mut damaged = clean_disk.clone();
            damaged.as_mut_slice()[0..64].fill(0xFF);
            let mut recovered = AstralisFs::mount(damaged).expect("backup superblock fallback");
            assert_eq!(
                recovered.read_file("/data/original.txt").unwrap(),
                b"version-1-committed"
            );
        }
    }

    // ========================================================================
    // FAT32 Tests (UEFI ESP Format, Dual-Boot Contiguous LBA, LFN, Dir Growth)
    // ========================================================================

    #[test]
    fn fat32_format_uefi_spec_compliance_and_contiguous_dual_boot() {
        // Real 64 MiB ESP (131,072 sectors of 512 bytes) to verify strict FATGEN103 >= 65,525 clusters!
        let mut dev = MemoryBlockDevice::new(131_072, 512);
        let bpb = format_fat32(&mut dev, "ASTRALIS").expect("format 64 MiB FAT32 ESP");

        assert_eq!(bpb.bytes_per_sector, 512);
        assert_eq!(bpb.reserved_sectors, 32);
        assert_eq!(bpb.num_fats, 2);
        assert_eq!(bpb.root_cluster, 2);
        assert_eq!(bpb.fs_info_sector, 1);
        assert_eq!(bpb.backup_boot_sector, 6);
        assert!(
            bpb.cluster_count() >= FAT32_MIN_SPEC_CLUSTERS,
            "64 MiB ESP must have >= 65525 clusters for UEFI OVMF compliance, got {}",
            bpb.cluster_count()
        );

        // Verify Backup Boot Sector (sector 6) == Sector 0 and Backup FSInfo (sector 7) == Sector 1
        let raw = dev.as_slice();
        assert_eq!(&raw[0..512], &raw[6 * 512..7 * 512]);
        assert_eq!(&raw[512..1024], &raw[7 * 512..8 * 512]);
        assert_eq!(&raw[510..512], &[0x55, 0xAA]);
        assert_eq!(&raw[82..90], b"FAT32   ");

        // Mount and populate UEFI + Legacy BIOS dual-boot ESP tree
        let mut fat = Fat32Fs::mount(dev).expect("mount FAT32 ESP");
        fat.create_dir_all("/EFI/BOOT").unwrap();
        fat.create_dir_all("/ASTRALIS/SLOT_A").unwrap();
        fat.create_dir_all("/ASTRALIS/SLOT_B").unwrap();

        let bootx64: Vec<u8> = (0..12_345usize).map(|i| ((i * 19 + 3) & 0xFF) as u8).collect();
        let boot_cfg = b"active_slot = A\nboot_mode = installed_disk\ndefault_lang = ko\n";
        fat.write_file("/EFI/BOOT/BOOTX64.EFI", &bootx64).unwrap();
        fat.write_file("/ASTRALIS/BOOT.CFG", boot_cfg).unwrap();

        // Create deliberate fragmentation before writing KERNEL.ELF contiguously!
        fat.write_file("/ASTRALIS/FRAG1.TMP", &[0x11u8; 1024]).unwrap();
        fat.write_file("/ASTRALIS/KEEP.TMP", &[0x22u8; 1024]).unwrap();
        fat.write_file("/ASTRALIS/FRAG2.TMP", &[0x33u8; 1024]).unwrap();
        fat.remove("/ASTRALIS/FRAG1.TMP").unwrap();
        fat.remove("/ASTRALIS/FRAG2.TMP").unwrap();

        // Write multi-cluster KERNEL.ELF strictly contiguously for Legacy BIOS HDD boot!
        let kernel_elf: Vec<u8> = (0..33_333usize)
            .map(|i| ((i * 73 + 17) & 0xFF) as u8)
            .collect();
        let kernel_lba = fat
            .write_file_contiguous("/ASTRALIS/SLOT_A/KERNEL.ELF", &kernel_elf)
            .expect("write_file_contiguous KERNEL.ELF");
        assert!(kernel_lba >= bpb.first_data_sector());
        assert_eq!(
            fat.file_first_lba("/ASTRALIS/SLOT_A/KERNEL.ELF"),
            Some(kernel_lba)
        );
        assert!(fat.is_file_contiguous("/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap());

        // Verify raw sectors on disk at `kernel_lba` match `kernel_elf` byte-for-byte!
        {
            let raw_disk = fat.device().as_slice();
            let byte_off = (kernel_lba as usize) * 512;
            assert_eq!(
                &raw_disk[byte_off..byte_off + kernel_elf.len()],
                kernel_elf.as_slice()
            );
        }

        // Verify FAT1 and FAT2 are 100% identical byte-for-byte!
        {
            let raw_disk = fat.device().as_slice();
            let fat1_start = (bpb.reserved_sectors as usize) * 512;
            let fat_bytes = (bpb.fat_size_sectors as usize) * 512;
            let fat2_start = fat1_start + fat_bytes;
            assert_eq!(
                &raw_disk[fat1_start..fat1_start + fat_bytes],
                &raw_disk[fat2_start..fat2_start + fat_bytes]
            );
        }

        // Remount from scratch and verify all files + case-insensitive lookup + LBA persistence
        let dev = fat.into_device();
        let mut remounted = Fat32Fs::mount(dev).expect("remount FAT32");
        assert_eq!(
            remounted.read_file("/efi/boot/bootx64.efi").unwrap(),
            bootx64
        );
        assert_eq!(
            remounted.read_file("/ASTRALIS/BOOT.CFG").unwrap(),
            boot_cfg
        );
        assert_eq!(
            remounted.read_file("/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap(),
            kernel_elf
        );
        assert_eq!(
            remounted.file_first_lba("/ASTRALIS/SLOT_A/KERNEL.ELF"),
            Some(kernel_lba)
        );
    }

    #[test]
    fn fat32_lfn_unicode_dir_growth_and_rename() {
        // Compact 4 MiB FAT32 disk (8192 sectors, 512B cluster) to stress multi-cluster dir growth.
        let dev = MemoryBlockDevice::new(8192, 512);
        let mut fat = Fat32Fs::format(dev, "LFNTEST").unwrap();

        fat.create_dir("/Documents").unwrap();

        let long_a = "astralis_very_long_configuration_filename_alpha.json";
        let long_b = "astralis_very_long_configuration_filename_beta.json";
        let korean = "아스트랄리스_사용자_안내문.txt";

        fat.write_file(&alloc::format!("/Documents/{}", long_a), b"alpha-data")
            .unwrap();
        fat.write_file(&alloc::format!("/Documents/{}", long_b), b"beta-data")
            .unwrap();
        fat.write_file(&alloc::format!("/Documents/{}", korean), "안녕하세요 Astralis!".as_bytes())
            .unwrap();

        // Create 20 more files to force `/Documents` directory cluster chain growth across clusters!
        for i in 0..20u32 {
            let p = alloc::format!("/Documents/Long_Numbered_File_{:02}.dat", i);
            let body = alloc::format!("payload-{}", i);
            fat.write_file(&p, body.as_bytes()).unwrap();
        }

        // Overwrite LFN file, rename LFN file across directory, delete an LFN file
        fat.write_file(&alloc::format!("/Documents/{}", long_a), b"alpha-updated-v2")
            .unwrap();
        fat.create_dir("/Archive").unwrap();
        fat.rename(
            &alloc::format!("/Documents/{}", long_b),
            &alloc::format!("/Archive/{}", long_b),
        )
        .unwrap();
        fat.remove("/Documents/Long_Numbered_File_05.dat").unwrap();

        // Remount and verify everything cleanly
        let dev = fat.into_device();
        let mut remounted = Fat32Fs::mount(dev).unwrap();

        assert_eq!(
            remounted
                .read_file(&alloc::format!("/Documents/{}", long_a))
                .unwrap(),
            b"alpha-updated-v2"
        );
        assert_eq!(
            remounted
                .read_file(&alloc::format!("/Archive/{}", long_b))
                .unwrap(),
            b"beta-data"
        );
        assert_eq!(
            remounted
                .read_file(&alloc::format!("/Documents/{}", korean))
                .unwrap(),
            "안녕하세요 Astralis!".as_bytes()
        );
        assert_eq!(
            remounted
                .read_file("/Documents/Long_Numbered_File_05.dat")
                .unwrap_err(),
            FsError::NotFound
        );
        assert_eq!(
            remounted
                .read_file("/Documents/Long_Numbered_File_19.dat")
                .unwrap(),
            b"payload-19"
        );

        let docs_list = remounted.read_dir("/Documents").unwrap();
        assert!(docs_list.iter().any(|e| e.name == long_a));
        assert!(docs_list.iter().any(|e| e.name == korean));
        assert!(!docs_list.iter().any(|e| e.name == long_b));
    }

    // ========================================================================
    // ISO-9660 + Rock Ridge Tests (Both 2048B CD-ROM & 512B Hybrid Disk!)
    // ========================================================================

    fn write_both_endian_u32(dst: &mut [u8], val: u32) {
        dst[0..4].copy_from_slice(&val.to_le_bytes());
        dst[4..8].copy_from_slice(&val.to_be_bytes());
    }

    fn write_both_endian_u16(dst: &mut [u8], val: u16) {
        dst[0..2].copy_from_slice(&val.to_le_bytes());
        dst[2..4].copy_from_slice(&val.to_be_bytes());
    }

    fn make_iso_dir_record(
        extent_lba: u32,
        data_len: u32,
        is_dir: bool,
        file_id: &[u8],
        system_use: &[u8],
    ) -> Vec<u8> {
        let pad = usize::from(file_id.len() % 2 == 0);
        let rec_len = 33 + file_id.len() + pad + system_use.len();
        assert!(rec_len <= 255);
        let mut rec = vec![0u8; rec_len];
        rec[0] = rec_len as u8;
        rec[1] = 0; // ext attr len
        write_both_endian_u32(&mut rec[2..10], extent_lba);
        write_both_endian_u32(&mut rec[10..18], data_len);
        // Recording date: 2026-12-26 12:00:00 UTC
        rec[18] = 126; // 1900 + 126 = 2026
        rec[19] = 12;
        rec[20] = 26;
        rec[21] = 12;
        rec[22] = 0;
        rec[23] = 0;
        rec[24] = 0;
        rec[25] = if is_dir { 0x02 } else { 0x00 };
        write_both_endian_u16(&mut rec[28..32], 1); // volume sequence number
        rec[32] = file_id.len() as u8;
        rec[33..33 + file_id.len()].copy_from_slice(file_id);
        let su_start = 33 + file_id.len() + pad;
        rec[su_start..su_start + system_use.len()].copy_from_slice(system_use);
        rec
    }

    fn make_rr_nm(chunk: &[u8], continue_flag: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + chunk.len());
        out.extend_from_slice(b"NM");
        out.push((5 + chunk.len()) as u8);
        out.push(1);
        out.push(if continue_flag { 0x01 } else { 0x00 });
        out.extend_from_slice(chunk);
        out
    }

    fn make_susp_ce(ce_lba: u32, ce_off: u32, ce_len: u32) -> Vec<u8> {
        let mut out = vec![0u8; 28];
        out[0..2].copy_from_slice(b"CE");
        out[2] = 28;
        out[3] = 1;
        write_both_endian_u32(&mut out[4..12], ce_lba);
        write_both_endian_u32(&mut out[12..20], ce_off);
        write_both_endian_u32(&mut out[20..28], ce_len);
        out
    }

    fn build_synthetic_iso() -> (Vec<u8>, Vec<u8>) {
        // 32 ISO sectors (64 KiB)
        let total_sectors = 32usize;
        let mut img = vec![0u8; total_sectors * ISO_SECTOR_SIZE];

        // Sector layout:
        // 16: Primary Volume Descriptor
        // 17: Volume Descriptor Set Terminator
        // 18: Root Directory
        // 19: /ASTRALIS directory
        // 20: README file content
        // 21..22: KERNEL.ELF content (3000 bytes spanning 2 ISO sectors!)
        // 23: Rock Ridge long file content
        // 24: CE continuation block for CE-backed Rock Ridge filename
        // 25: CE file content

        let readme_data = b"Welcome to Astralis OS Live CD!";
        let kernel_data: Vec<u8> = (0..3000usize).map(|i| ((i * 29 + 5) & 0xFF) as u8).collect();
        let rr_file_data = b"Rock Ridge multi-NM file payload!";
        let ce_file_data = b"Rock Ridge CE continuation file payload!";

        img[20 * ISO_SECTOR_SIZE..20 * ISO_SECTOR_SIZE + readme_data.len()]
            .copy_from_slice(readme_data);
        img[21 * ISO_SECTOR_SIZE..21 * ISO_SECTOR_SIZE + kernel_data.len()]
            .copy_from_slice(&kernel_data);
        img[23 * ISO_SECTOR_SIZE..23 * ISO_SECTOR_SIZE + rr_file_data.len()]
            .copy_from_slice(rr_file_data);
        img[25 * ISO_SECTOR_SIZE..25 * ISO_SECTOR_SIZE + ce_file_data.len()]
            .copy_from_slice(ce_file_data);

        // Sector 24: CE continuation area with NM entry
        let ce_nm = make_rr_nm(b"Continuation-Area-Filename.txt", false);
        img[24 * ISO_SECTOR_SIZE..24 * ISO_SECTOR_SIZE + ce_nm.len()].copy_from_slice(&ce_nm);

        // Sector 19: /ASTRALIS directory
        let mut astralis_dir = Vec::new();
        astralis_dir.extend_from_slice(&make_iso_dir_record(19, ISO_SECTOR_SIZE as u32, true, &[0x00], &[]));
        astralis_dir.extend_from_slice(&make_iso_dir_record(18, ISO_SECTOR_SIZE as u32, true, &[0x01], &[]));
        astralis_dir.extend_from_slice(&make_iso_dir_record(
            21,
            kernel_data.len() as u32,
            false,
            b"KERNEL.ELF;1",
            &[],
        ));
        img[19 * ISO_SECTOR_SIZE..19 * ISO_SECTOR_SIZE + astralis_dir.len()]
            .copy_from_slice(&astralis_dir);

        // Sector 18: Root directory
        let sp_entry = [b'S', b'P', 7, 1, 0xBE, 0xEF, 0];
        let mut root_dir = Vec::new();
        root_dir.extend_from_slice(&make_iso_dir_record(
            18,
            ISO_SECTOR_SIZE as u32,
            true,
            &[0x00],
            &sp_entry,
        ));
        root_dir.extend_from_slice(&make_iso_dir_record(
            18,
            ISO_SECTOR_SIZE as u32,
            true,
            &[0x01],
            &[],
        ));
        root_dir.extend_from_slice(&make_iso_dir_record(
            19,
            ISO_SECTOR_SIZE as u32,
            true,
            b"ASTRALIS",
            &[],
        ));
        // Plain ISO file with trailing dot and ;1 version suffix -> "README"
        root_dir.extend_from_slice(&make_iso_dir_record(
            20,
            readme_data.len() as u32,
            false,
            b"README.;1",
            &[],
        ));
        // Multi-part Rock Ridge NM entry (CONTINUE flag)
        let mut rr_su = make_rr_nm(b"Astralis-Release-", true);
        rr_su.extend_from_slice(&make_rr_nm(b"Notes-2026.md", false));
        root_dir.extend_from_slice(&make_iso_dir_record(
            23,
            rr_file_data.len() as u32,
            false,
            b"NOTES.MD;1",
            &rr_su,
        ));
        // Rock Ridge entry using SUSP CE continuation area
        let ce_su = make_susp_ce(24, 0, ce_nm.len() as u32);
        root_dir.extend_from_slice(&make_iso_dir_record(
            25,
            ce_file_data.len() as u32,
            false,
            b"CEFILE.TXT;1",
            &ce_su,
        ));
        img[18 * ISO_SECTOR_SIZE..18 * ISO_SECTOR_SIZE + root_dir.len()]
            .copy_from_slice(&root_dir);

        // Sector 16: Primary Volume Descriptor
        let pvd = &mut img[16 * ISO_SECTOR_SIZE..17 * ISO_SECTOR_SIZE];
        pvd[0] = 1; // Primary Volume Descriptor
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        let mut vol_id = [b' '; 32];
        vol_id[..11].copy_from_slice(b"ASTRALIS_OS");
        pvd[40..72].copy_from_slice(&vol_id);
        write_both_endian_u32(&mut pvd[80..88], total_sectors as u32);
        write_both_endian_u16(&mut pvd[128..132], ISO_SECTOR_SIZE as u16);
        let root_rec = make_iso_dir_record(18, ISO_SECTOR_SIZE as u32, true, &[0x00], &[]);
        assert_eq!(root_rec.len(), 34);
        pvd[156..190].copy_from_slice(&root_rec);

        // Sector 17: Volume Descriptor Set Terminator
        let term = &mut img[17 * ISO_SECTOR_SIZE..18 * ISO_SECTOR_SIZE];
        term[0] = 255;
        term[1..6].copy_from_slice(b"CD001");
        term[6] = 1;

        (img, kernel_data)
    }

    #[test]
    fn iso9660_rock_ridge_works_on_both_2048b_and_512b_sector_devices() {
        let (iso_bytes, kernel_data) = build_synthetic_iso();

        for sector_size in [2048usize, 512usize] {
            let dev = MemoryBlockDevice::from_bytes(iso_bytes.clone(), sector_size)
                .with_read_only(true);
            let mut iso = Iso9660Fs::mount(dev).expect("mount ISO-9660");
            assert_eq!(iso.volume_label(), "ASTRALIS_OS");
            assert_eq!(iso.logical_block_size(), 2048);

            let root_entries = iso.read_dir("/").unwrap();
            assert_eq!(root_entries.len(), 4);
            assert!(root_entries.iter().any(|e| e.name == "ASTRALIS" && e.is_dir));
            assert!(root_entries.iter().any(|e| e.name == "README" && !e.is_dir));
            assert!(root_entries
                .iter()
                .any(|e| e.name == "Astralis-Release-Notes-2026.md" && !e.is_dir));
            assert!(root_entries
                .iter()
                .any(|e| e.name == "Continuation-Area-Filename.txt" && !e.is_dir));

            assert_eq!(
                iso.read_file("/README").unwrap(),
                b"Welcome to Astralis OS Live CD!"
            );
            assert_eq!(
                iso.read_file("/ASTRALIS/KERNEL.ELF").unwrap(),
                kernel_data
            );
            assert_eq!(
                iso.read_file("/astralis/kernel.elf").unwrap(),
                kernel_data
            );
            assert_eq!(
                iso.read_file("/Astralis-Release-Notes-2026.md").unwrap(),
                b"Rock Ridge multi-NM file payload!"
            );
            assert_eq!(
                iso.read_file("/Continuation-Area-Filename.txt").unwrap(),
                b"Rock Ridge CE continuation file payload!"
            );

            // Enforce read-only
            assert_eq!(
                iso.write_file("/NEW.TXT", b"x").unwrap_err(),
                FsError::ReadOnly
            );
            assert_eq!(iso.create_dir("/NEWDIR").unwrap_err(), FsError::ReadOnly);
            assert_eq!(iso.remove("/README").unwrap_err(), FsError::ReadOnly);
            assert_eq!(
                iso.rename("/README", "/X").unwrap_err(),
                FsError::ReadOnly
            );
        }
    }

    // ========================================================================
    // VFS Multi-Mount Routing + MemFs + Dynamic /proc & /dev Tests
    // ========================================================================

    #[test]
    fn vfs_multi_mount_routing_and_cross_mount_install_flow() {
        let root_dev = MemoryBlockDevice::new(256 * 8, 512);
        let root_fs = AstralisFs::format(root_dev, "RootFS").unwrap();

        let esp_dev = MemoryBlockDevice::new(4096, 512);
        let esp_fs = Fat32Fs::format(esp_dev, "ESP").unwrap();

        let (iso_bytes, iso_kernel) = build_synthetic_iso();
        let cdrom_dev = MemoryBlockDevice::from_bytes(iso_bytes, 2048).with_read_only(true);
        let cdrom_fs = Iso9660Fs::mount(cdrom_dev).unwrap();

        let tmp_fs = MemFs::new("tmp");
        let dev_fs = MemFs::new_devfs();

        static UPTIME_TICKS: AtomicU64 = AtomicU64::new(42);
        let mut proc_fs = MemFs::new_procfs();
        proc_fs
            .register_dynamic_file(
                "/uptime",
                Box::new(|| {
                    let t = UPTIME_TICKS.fetch_add(1, Ordering::Relaxed);
                    Ok(alloc::format!("{}\n", t).into_bytes())
                }),
            )
            .unwrap();

        let mut vfs = Vfs::new();
        vfs.mount(MOUNT_ROOT, Box::new(root_fs)).unwrap();
        vfs.mount(MOUNT_BOOT, Box::new(esp_fs)).unwrap();
        vfs.mount(MOUNT_CDROM, Box::new(cdrom_fs)).unwrap();
        vfs.mount(MOUNT_DEV, Box::new(dev_fs)).unwrap();
        vfs.mount(MOUNT_PROC, Box::new(proc_fs)).unwrap();
        vfs.mount(MOUNT_TMP, Box::new(tmp_fs)).unwrap();

        // Duplicate mount rejected
        assert_eq!(
            vfs.mount("/tmp", Box::new(MemFs::new("dup"))).unwrap_err(),
            FsError::AlreadyExists
        );

        // Longest-prefix boundary check: `/bootloader.txt` MUST go to `/`, NOT `/boot`!
        vfs.write_file("/bootloader.txt", b"on-root-astralisfs")
            .unwrap();
        assert_eq!(
            vfs.fs_stats_for("/bootloader.txt").unwrap().fs_type,
            "astralisfs"
        );
        assert_eq!(vfs.fs_stats_for("/boot").unwrap().fs_type, "fat32");
        assert_eq!(vfs.fs_stats_for("/cdrom").unwrap().fs_type, "iso9660");
        assert_eq!(vfs.fs_stats_for("/tmp").unwrap().fs_type, "memfs");

        // `read_dir("/")` includes both root files and child mount points
        let root_list = vfs.read_dir("/").unwrap();
        for expected in ["bootloader.txt", "boot", "cdrom", "dev", "proc", "tmp"] {
            assert!(
                root_list.iter().any(|e| e.name == expected),
                "missing `{}` in VFS root listing",
                expected
            );
        }

        // Installer-like cross-mount copy from `/cdrom` -> `/boot` (both regular and contiguous!)
        vfs.create_dir_all("/boot/ASTRALIS/SLOT_A").unwrap();
        let copied = vfs
            .copy_file("/cdrom/ASTRALIS/KERNEL.ELF", "/boot/ASTRALIS/SLOT_A/KERNEL.ELF")
            .unwrap();
        assert_eq!(copied as usize, iso_kernel.len());
        assert_eq!(
            vfs.read_file("/boot/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap(),
            iso_kernel
        );

        // Contiguous write through VFS directly to FAT32 ESP
        vfs.create_dir_all("/boot/ASTRALIS/SLOT_B").unwrap();
        let slot_b_lba = vfs
            .write_file_contiguous("/boot/ASTRALIS/SLOT_B/KERNEL.ELF", &iso_kernel)
            .unwrap();
        assert!(slot_b_lba > 0);
        assert_eq!(
            vfs.file_first_lba("/boot/ASTRALIS/SLOT_B/KERNEL.ELF"),
            Some(slot_b_lba)
        );
        // Contiguous write on MemFs returns NotSupported
        assert_eq!(
            vfs.write_file_contiguous("/tmp/x", b"123").unwrap_err(),
            FsError::NotSupported
        );

        // Dynamic `/proc/uptime` updates on each read, `/dev/null` discards writes
        assert_eq!(vfs.read_file("/proc/uptime").unwrap(), b"42\n");
        assert_eq!(vfs.read_file("/proc/uptime").unwrap(), b"43\n");
        vfs.write_file("/dev/null", b"discarded").unwrap();
        assert_eq!(vfs.read_file("/dev/null").unwrap(), b"");
        assert_eq!(vfs.read_file("/dev/zero").unwrap().len(), 4096);

        // `/tmp` operations + cross-device rename rejection
        vfs.create_dir("/tmp/work").unwrap();
        vfs.write_file("/tmp/work/a.txt", b"hello").unwrap();
        vfs.rename("/tmp/work/a.txt", "/tmp/work/b.txt").unwrap();
        assert_eq!(vfs.read_file("/tmp/work/b.txt").unwrap(), b"hello");
        assert_eq!(
            vfs.rename("/tmp/work/b.txt", "/bootloader_moved.txt")
                .unwrap_err(),
            FsError::CrossDevice
        );

        // Path traversal normalization across mount points
        assert_eq!(
            vfs.read_file("/tmp/../boot/ASTRALIS/SLOT_A/../SLOT_B/KERNEL.ELF")
                .unwrap(),
            iso_kernel
        );

        // Cannot remove active mount point directly; unmount works cleanly
        assert_eq!(vfs.remove("/tmp").unwrap_err(), FsError::PermissionDenied);
        let _unmounted = vfs.unmount("/tmp").unwrap();
        assert!(!vfs.mount_points().contains(&String::from("/tmp")));

        vfs.sync().unwrap();
    }

    #[test]
    fn astralisfs_wal_rejects_corrupted_logged_block_crc() {
        let base_dev = MemoryBlockDevice::new(256 * 8, 512);
        let mut fs = AstralisFs::format(base_dev, "CrcJournal").unwrap();
        fs.write_file("/safe.txt", b"intact-before-crash").unwrap();
        let clean_disk = fs.into_device();

        // Capture a committed-but-uncheckpointed journal transaction.
        let mut armed = CrashSimDevice::new(clean_disk);
        armed.arm_cut_after_flushes(2);
        let mut fs = AstralisFs::mount(armed).unwrap();
        let journal_start = fs.superblock().journal_start;
        fs.write_file("/safe.txt", b"new-payload-with-corrupted-journal")
            .unwrap();
        let mut damaged_journal_disk = fs.into_device().inner;

        // Flip a byte inside the first logged data block in the journal (journal_start + 2).
        let corrupt_offset = ((journal_start + 2) as usize) * ASTRALIS_BLOCK_SIZE + 16;
        damaged_journal_disk.as_mut_slice()[corrupt_offset] ^= 0xAA;

        // Replay MUST detect the data CRC-32 mismatch, discard the corrupted transaction,
        // and leave the pre-crash home blocks untouched!
        let mut recovered = AstralisFs::mount(damaged_journal_disk).unwrap();
        assert_eq!(recovered.replayed_transactions(), 0);
        assert_eq!(
            recovered.read_file("/safe.txt").unwrap(),
            b"intact-before-crash"
        );
    }

    #[test]
    fn fat32_contiguous_overwrite_and_exact_13_26_char_lfn_and_dir_move() {
        let dev = MemoryBlockDevice::new(8192, 512);
        let mut fat = Fat32Fs::format(dev, "EDGE32").unwrap();

        // Exact 13-char and 26-char LFN boundary names (no trailing NUL/0xFFFF padding).
        let name13 = "abcdefghijklm";
        let name26 = "abcdefghijklmnopqrstuvwxyz";
        fat.write_file(&alloc::format!("/{}", name13), b"thirteen").unwrap();
        fat.write_file(&alloc::format!("/{}", name26), b"twenty-six").unwrap();

        // Contiguous file write followed by contiguous overwrite (grow then shrink).
        let v1 = vec![0xA1u8; 4096];
        let lba1 = fat.write_file_contiguous("/KERNEL.ELF", &v1).unwrap();
        assert_eq!(fat.file_first_lba("/KERNEL.ELF"), Some(lba1));
        assert!(fat.is_file_contiguous("/KERNEL.ELF").unwrap());

        let v2: Vec<u8> = (0..14_500usize).map(|i| (i & 0xFF) as u8).collect();
        let lba2 = fat.write_file_contiguous("/KERNEL.ELF", &v2).unwrap();
        assert_eq!(fat.file_first_lba("/KERNEL.ELF"), Some(lba2));
        assert!(fat.is_file_contiguous("/KERNEL.ELF").unwrap());
        {
            let raw = fat.device().as_slice();
            let off = (lba2 as usize) * 512;
            assert_eq!(&raw[off..off + v2.len()], v2.as_slice());
        }

        // Cross-directory move of a subdirectory containing a file
        fat.create_dir("/dir_src").unwrap();
        fat.create_dir("/dir_src/nested").unwrap();
        fat.write_file("/dir_src/nested/inside.txt", b"nested-ok")
            .unwrap();
        fat.create_dir("/dir_dst").unwrap();
        fat.rename("/dir_src/nested", "/dir_dst/nested_moved")
            .unwrap();

        let dev = fat.into_device();
        let mut remounted = Fat32Fs::mount(dev).unwrap();
        assert_eq!(
            remounted.read_file(&alloc::format!("/{}", name13)).unwrap(),
            b"thirteen"
        );
        assert_eq!(
            remounted.read_file(&alloc::format!("/{}", name26)).unwrap(),
            b"twenty-six"
        );
        assert_eq!(remounted.read_file("/KERNEL.ELF").unwrap(), v2);
        assert_eq!(
            remounted.read_file("/dir_dst/nested_moved/inside.txt").unwrap(),
            b"nested-ok"
        );
    }

    #[test]
    fn memfs_quota_enforcement() {
        let mut mem = MemFs::with_options("memfs", "tiny", 1024, false);
        mem.write_file("/a.bin", &[1u8; 600]).unwrap();
        assert_eq!(mem.write_file("/b.bin", &[2u8; 500]).unwrap_err(), FsError::NoSpace);
        // Overwriting /a.bin with 900 bytes succeeds because old 600 bytes are reclaimed.
        mem.write_file("/a.bin", &[3u8; 900]).unwrap();
        let st = mem.fs_stats().unwrap();
        assert_eq!(st.total_bytes, 1024);
        assert_eq!(st.used_bytes, 900);
        assert_eq!(st.free_bytes, 124);
    }
}
