//! End-to-end smoke test for `mkiso --skip-cargo-build` using a synthetic x86_64 ELF64
//! kernel and real `boot-uefi` (`BOOTX64.EFI`) + `boot-bios` (`mbr.bin`, `bios_stage.bin`).

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use astralis_abi::{
    BlockDevice, BootMode, BootSlotConfig, Elf64File, HalError, Language, StorageBus,
    StorageDeviceInfo, ELF64_HEADER_SIZE, ELF64_PHDR_SIZE, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC,
    EM_X86_64, ET_EXEC, EV_CURRENT, KERNEL_VIRT_BASE, PF_R, PF_W, PF_X, PT_LOAD, SLOT_A,
};
use astralis_fs::fat32::{Fat32Fs, FAT32_MIN_SPEC_CLUSTERS};
use astralis_fs::iso9660::Iso9660Fs;
use astralis_fs::{FileSystem, MemoryBlockDevice};
use astralis_updater::bundle::AupdPackage;
use astralis_updater::ed25519::ASTRALIS_UPDATE_PUBKEY;
use mkiso::initrd::{InitrdReader, INITRD_DATA_ALIGN};
use mkiso::iso::{
    decode_astb_header, find_iso_file_extent, ISO_SECTOR_SIZE, PENDING_SLOT_NONE, SECTOR_SIZE_ISO,
};

struct TempCleanup(PathBuf);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// File-backed read-only [`BlockDevice`] so we can mount a 40+ MiB `.iso` with `Iso9660Fs`
/// without copying the entire image into RAM.
struct FileBlockDevice {
    file: File,
    sector_size: usize,
    sector_count: u64,
}

impl FileBlockDevice {
    fn open(path: &Path, sector_size: usize) -> Self {
        let file = File::open(path).expect("open ISO as FileBlockDevice");
        let len = file.metadata().expect("stat ISO").len();
        Self {
            file,
            sector_size,
            sector_count: len / (sector_size as u64),
        }
    }
}

impl BlockDevice for FileBlockDevice {
    fn info(&self) -> StorageDeviceInfo {
        StorageDeviceInfo {
            id: 0,
            name: "iso0".to_string(),
            model: "Astralis Test ISO".to_string(),
            serial: "ISO-0001".to_string(),
            bus: StorageBus::RamDisk,
            sector_size: self.sector_size as u32,
            total_sectors: self.sector_count,
            read_only: true,
            removable: true,
            is_ssd: false,
            link_speed: "HOST".to_string(),
        }
    }

    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn sector_count(&self) -> u64 {
        self.sector_count
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        if buf.len() % self.sector_size != 0 {
            return Err(HalError::InvalidParam);
        }
        let off = lba
            .checked_mul(self.sector_size as u64)
            .ok_or(HalError::OutOfBounds)?;
        self.file
            .seek(SeekFrom::Start(off))
            .map_err(|_| HalError::IoError)?;
        self.file.read_exact(buf).map_err(|_| HalError::IoError)
    }

    fn write_sectors(&mut self, _lba: u64, _buf: &[u8]) -> Result<(), HalError> {
        Err(HalError::ReadOnly)
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

/// Constructs a minimal valid higher-half x86_64 ELF64 binary with `.text` and `.data` PT_LOAD segments.
fn build_synthetic_kernel_elf() -> Vec<u8> {
    // Simple x86_64 `cli; hlt; jmp -3` loop in .text
    let code: [u8; 8] = [0xFA, 0xF4, 0xEB, 0xFD, 0x90, 0x90, 0x90, 0x90];
    let data = b"ASTRALIS-DUMMY-KERNEL-ELF-1.0.0\0";

    let phoff = ELF64_HEADER_SIZE as u64;
    let phnum: u16 = 2;
    let code_off = 0x1000usize;
    let data_off = 0x2000usize;
    let total_len = data_off + data.len();

    let mut buf = vec![0u8; total_len];
    buf[0..4].copy_from_slice(&ELF_MAGIC);
    buf[4] = ELFCLASS64;
    buf[5] = ELFDATA2LSB;
    buf[6] = EV_CURRENT;
    buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
    buf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
    buf[20..24].copy_from_slice(&(EV_CURRENT as u32).to_le_bytes());
    buf[24..32].copy_from_slice(&(KERNEL_VIRT_BASE + 0x1000).to_le_bytes());
    buf[32..40].copy_from_slice(&phoff.to_le_bytes());
    buf[52..54].copy_from_slice(&(ELF64_HEADER_SIZE as u16).to_le_bytes());
    buf[54..56].copy_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes());
    buf[56..58].copy_from_slice(&phnum.to_le_bytes());

    // Program header 0: R|X .text
    let p0 = ELF64_HEADER_SIZE;
    buf[p0..p0 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
    buf[p0 + 4..p0 + 8].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
    buf[p0 + 8..p0 + 16].copy_from_slice(&(code_off as u64).to_le_bytes());
    buf[p0 + 16..p0 + 24].copy_from_slice(&(KERNEL_VIRT_BASE + 0x1000).to_le_bytes());
    buf[p0 + 24..p0 + 32].copy_from_slice(&0x0020_1000u64.to_le_bytes());
    buf[p0 + 32..p0 + 40].copy_from_slice(&(code.len() as u64).to_le_bytes());
    buf[p0 + 40..p0 + 48].copy_from_slice(&0x1000u64.to_le_bytes());
    buf[p0 + 48..p0 + 56].copy_from_slice(&0x1000u64.to_le_bytes());

    // Program header 1: R|W .data + .bss
    let p1 = ELF64_HEADER_SIZE + ELF64_PHDR_SIZE;
    buf[p1..p1 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
    buf[p1 + 4..p1 + 8].copy_from_slice(&(PF_R | PF_W).to_le_bytes());
    buf[p1 + 8..p1 + 16].copy_from_slice(&(data_off as u64).to_le_bytes());
    buf[p1 + 16..p1 + 24].copy_from_slice(&(KERNEL_VIRT_BASE + 0x2000).to_le_bytes());
    buf[p1 + 24..p1 + 32].copy_from_slice(&0x0020_2000u64.to_le_bytes());
    buf[p1 + 32..p1 + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
    buf[p1 + 40..p1 + 48].copy_from_slice(&0x2000u64.to_le_bytes());
    buf[p1 + 48..p1 + 56].copy_from_slice(&0x1000u64.to_le_bytes());

    buf[code_off..code_off + code.len()].copy_from_slice(&code);
    buf[data_off..data_off + data.len()].copy_from_slice(data);

    let parsed = Elf64File::parse(&buf).expect("synthetic kernel ELF64 must be valid");
    assert_eq!(parsed.entry_point(), KERNEL_VIRT_BASE + 0x1000);
    buf
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("tools/mkiso must live two levels below workspace root")
        .to_path_buf()
}

fn build_real_bootloaders(root: &Path, target_dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    // 1. Build real UEFI bootloader (`boot-uefi`, x86_64-unknown-uefi)
    let uefi_manifest = root.join("crates/boot-uefi/Cargo.toml");
    let uefi_status = Command::new("cargo")
        .env("CARGO_TARGET_DIR", target_dir)
        .args([
            "build",
            "--manifest-path",
            uefi_manifest.to_str().unwrap(),
            "--target",
            "x86_64-unknown-uefi",
            "--release",
        ])
        .status()
        .expect("spawn cargo build boot-uefi");
    assert!(uefi_status.success(), "boot-uefi build failed");
    let uefi_efi = target_dir.join("x86_64-unknown-uefi/release/boot-uefi.efi");
    assert!(uefi_efi.is_file(), "missing built boot-uefi.efi");

    // 2. Build real Legacy BIOS bootloaders (`mbr.bin`, `bios_stage.bin`)
    let bios_script = root.join("crates/boot-bios/build_bins.sh");
    let bios_out = target_dir.join("boot-bios-bins");
    let bios_status = Command::new("bash")
        .env("CARGO_TARGET_DIR", target_dir)
        .arg(&bios_script)
        .arg(&bios_out)
        .status()
        .expect("spawn boot-bios/build_bins.sh");
    assert!(bios_status.success(), "boot-bios build_bins.sh failed");

    let mbr_bin = bios_out.join("mbr.bin");
    let bios_stage_bin = bios_out.join("bios_stage.bin");
    assert!(mbr_bin.is_file(), "missing built mbr.bin");
    assert!(bios_stage_bin.is_file(), "missing built bios_stage.bin");

    (uefi_efi, mbr_bin, bios_stage_bin)
}

#[test]
fn mkiso_skip_cargo_build_produces_valid_dual_eltorito_bios_and_uefi_iso() {
    let root = workspace_root();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!(
        "astralis-mkiso-smoke-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&tmp_dir).expect("create temp test dir");
    let _cleanup = TempCleanup(tmp_dir.clone());

    // Reuse CARGO_TARGET_DIR if set (e.g. /tmp/cargo-w3-mkiso) so bootloader compilation is cached.
    let bootloader_target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| tmp_dir.join("target"));

    let (uefi_efi, mbr_bin, bios_stage_bin) =
        build_real_bootloaders(&root, &bootloader_target_dir);

    let dummy_kernel = build_synthetic_kernel_elf();
    let kernel_path = tmp_dir.join("DUMMY_KERNEL.ELF");
    fs::write(&kernel_path, &dummy_kernel).expect("write dummy kernel");

    let iso_path = tmp_dir.join("astralis-smoke.iso");

    // Run the real compiled `mkiso` CLI with `--skip-cargo-build`.
    let mkiso_bin = env!("CARGO_BIN_EXE_mkiso");
    let run = Command::new(mkiso_bin)
        .args([
            "--skip-cargo-build",
            "--kernel",
            kernel_path.to_str().unwrap(),
            "--uefi",
            uefi_efi.to_str().unwrap(),
            "--bios-stage",
            bios_stage_bin.to_str().unwrap(),
            "--mbr",
            mbr_bin.to_str().unwrap(),
            "--out",
            iso_path.to_str().unwrap(),
            "--workspace-root",
            root.to_str().unwrap(),
        ])
        .output()
        .expect("spawn mkiso CLI");

    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "mkiso CLI failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Astralis OS Hybrid Dual-Boot ISO Built Successfully"),
        "expected crisp build summary in stdout:\n{stdout}"
    );
    assert!(iso_path.is_file(), "output ISO file not created");

    // 1. Verify BOTH El Torito BIOS and UEFI boot entries via `xorriso -indev <iso> -toc`.
    let toc = Command::new("xorriso")
        .args([
            "-indev",
            iso_path.to_str().unwrap(),
            "-toc",
            "-report_el_torito",
            "plain",
        ])
        .output()
        .expect("run xorriso -toc");
    let toc_out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&toc.stdout),
        String::from_utf8_lossy(&toc.stderr)
    );
    assert!(toc.status.success(), "xorriso -toc failed:\n{toc_out}");
    assert!(
        toc_out.contains("Boot record  : El Torito"),
        "ISO missing El Torito boot record:\n{toc_out}"
    );
    assert!(
        toc_out.contains("'/BOOT/BIOS/BIOS_ISO.BIN'"),
        "ISO missing BIOS El Torito boot image:\n{toc_out}"
    );
    assert!(
        toc_out.contains("'/BOOT/EFI/EFIBOOT.IMG' , platform_id=0xEF"),
        "ISO missing UEFI El Torito (0xEF) boot image:\n{toc_out}"
    );
    assert!(
        toc_out.contains("1  BIOS  y   none  0x0000  0x00     64"),
        "BIOS El Torito entry must have no-emul + 64x512B (32 KiB) load size:\n{toc_out}"
    );
    assert!(
        toc_out.contains("2  UEFI  y   none"),
        "UEFI El Torito entry must be no-emul:\n{toc_out}"
    );

    // 2. Verify post-ISO in-place ASTB header bytes directly on disk inside the `.iso`.
    let mut iso_file = File::open(&iso_path).expect("open generated ISO");
    let bios_ext = find_iso_file_extent(&mut iso_file, "/BOOT/BIOS/BIOS_ISO.BIN").unwrap();
    let kernel_ext = find_iso_file_extent(&mut iso_file, "/ASTRALIS/KERNEL.ELF").unwrap();
    let initrd_ext = find_iso_file_extent(&mut iso_file, "/ASTRALIS/INITRD.IMG").unwrap();

    let mut bios_first_sec = [0u8; ISO_SECTOR_SIZE];
    iso_file
        .seek(SeekFrom::Start(bios_ext.byte_offset()))
        .unwrap();
    iso_file.read_exact(&mut bios_first_sec).unwrap();

    let astb = decode_astb_header(&bios_first_sec).expect("ASTB header in ISO must decode");
    assert_eq!(astb.magic, *b"ASTB");
    assert_eq!(astb.version, 1);
    assert_eq!(astb.sector_size, SECTOR_SIZE_ISO);
    assert_eq!(astb.boot_mode, BootMode::LiveInstaller as u8);
    assert_eq!(astb.active_slot, SLOT_A);
    assert_eq!(astb.pending_slot, PENDING_SLOT_NONE);
    assert_eq!(astb.boot_attempts, 0);
    assert_eq!(astb.slot_a_kernel_lba, kernel_ext.lba);
    assert_eq!(astb.slot_a_kernel_bytes, dummy_kernel.len() as u32);
    assert_eq!(astb.slot_a_initrd_lba, initrd_ext.lba);
    assert_eq!(astb.slot_a_initrd_bytes, initrd_ext.size);

    // Confirm raw LBA read at `slot_a_kernel_lba * 2048` matches dummy KERNEL.ELF byte-for-byte!
    let mut raw_kernel_from_lba = vec![0u8; astb.slot_a_kernel_bytes as usize];
    iso_file
        .seek(SeekFrom::Start(astb.slot_a_kernel_lba * ISO_SECTOR_SIZE as u64))
        .unwrap();
    iso_file.read_exact(&mut raw_kernel_from_lba).unwrap();
    assert_eq!(raw_kernel_from_lba, dummy_kernel);

    // Confirm raw LBA read at `slot_a_initrd_lba * 2048` parses as ASTRINIT archive!
    let mut raw_initrd_from_lba = vec![0u8; astb.slot_a_initrd_bytes as usize];
    iso_file
        .seek(SeekFrom::Start(astb.slot_a_initrd_lba * ISO_SECTOR_SIZE as u64))
        .unwrap();
    iso_file.read_exact(&mut raw_initrd_from_lba).unwrap();
    let initrd_reader =
        InitrdReader::parse(&raw_initrd_from_lba).expect("raw LBA INITRD.IMG must parse");
    for meta in initrd_reader.entries() {
        assert_eq!(meta.offset % INITRD_DATA_ALIGN as u64, 0);
    }
    assert!(initrd_reader.get("astralis_font.afnt").unwrap().len() > 100_000);
    assert_eq!(
        initrd_reader.get("payload/BOOTX64.EFI").unwrap(),
        fs::read(&uefi_efi).unwrap().as_slice()
    );
    assert_eq!(
        initrd_reader.get("payload/mbr.bin").unwrap(),
        fs::read(&mbr_bin).unwrap().as_slice()
    );
    assert_eq!(
        initrd_reader.get("payload/bios_stage.bin").unwrap(),
        fs::read(&bios_stage_bin).unwrap().as_slice()
    );
    let initrd_aupd = initrd_reader.get("payload/update_v1.0.1.aupd").unwrap();
    let verified_aupd = AupdPackage::parse_and_verify(initrd_aupd, &ASTRALIS_UPDATE_PUBKEY)
        .expect("initrd v1.0.1 .aupd must verify with embedded pubkey");
    assert_eq!(verified_aupd.manifest.version, "1.0.1");
    assert_eq!(verified_aupd.kernel, dummy_kernel.as_slice());
    assert!(std::str::from_utf8(initrd_reader.get("etc/os-release").unwrap())
        .unwrap()
        .contains("Astralis OS"));
    assert_eq!(initrd_reader.get("etc/version.txt").unwrap(), b"1.0.0\n");

    // 3. Mount the entire ISO via Astralis kernel's own `Iso9660Fs` driver and verify all files!
    let dev = FileBlockDevice::open(&iso_path, ISO_SECTOR_SIZE);
    let mut iso_fs = Iso9660Fs::mount(dev).expect("Iso9660Fs must mount generated ISO");
    assert_eq!(iso_fs.volume_label(), "ASTRALIS_OS");
    assert_eq!(iso_fs.read_file("/ASTRALIS/KERNEL.ELF").unwrap(), dummy_kernel);
    assert_eq!(
        iso_fs.read_file("/ASTRALIS/INITRD.IMG").unwrap(),
        raw_initrd_from_lba
    );
    assert_eq!(
        iso_fs.read_file("/EFI/BOOT/BOOTX64.EFI").unwrap(),
        fs::read(&uefi_efi).unwrap()
    );
    assert_eq!(
        iso_fs.read_file("/ASTRALIS/PAYLOAD/MBR.BIN").unwrap(),
        fs::read(&mbr_bin).unwrap()
    );
    assert_eq!(
        iso_fs.read_file("/ASTRALIS/PAYLOAD/BIOS_STAGE.BIN").unwrap(),
        fs::read(&bios_stage_bin).unwrap()
    );
    assert_eq!(
        iso_fs.read_file("/ASTRALIS/UPDATES/ASTRALIS_1_0_1.AUPD").unwrap(),
        initrd_aupd
    );
    assert_eq!(
        iso_fs.read_file("/ASTRALIS/UPDATES/astralis-1.0.1.aupd").unwrap(),
        initrd_aupd
    );
    assert!(String::from_utf8(iso_fs.read_file("/README.TXT").unwrap())
        .unwrap()
        .contains("Astralis OS"));

    // 4. Mount embedded `/BOOT/EFI/EFIBOOT.IMG` with `Fat32Fs` and verify UEFI boot files!
    let efiboot_bytes = iso_fs.read_file("/BOOT/EFI/EFIBOOT.IMG").unwrap();
    let esp_dev = MemoryBlockDevice::from_bytes(efiboot_bytes, 512);
    let mut esp_fs = Fat32Fs::mount(esp_dev).expect("Fat32Fs must mount EFIBOOT.IMG from ISO");
    assert!(esp_fs.bpb().cluster_count() >= FAT32_MIN_SPEC_CLUSTERS);
    assert_eq!(
        esp_fs.read_file("/EFI/BOOT/BOOTX64.EFI").unwrap(),
        fs::read(&uefi_efi).unwrap()
    );
    assert_eq!(
        esp_fs.read_file("/ASTRALIS/SLOT_A/KERNEL.ELF").unwrap(),
        dummy_kernel
    );
    assert_eq!(
        esp_fs.read_file("/ASTRALIS/SLOT_A/INITRD.IMG").unwrap(),
        raw_initrd_from_lba
    );
    let boot_cfg_bytes = esp_fs.read_file("/ASTRALIS/BOOT.CFG").unwrap();
    let boot_cfg = BootSlotConfig::parse(std::str::from_utf8(&boot_cfg_bytes).unwrap()).unwrap();
    assert_eq!(boot_cfg.boot_mode, BootMode::LiveInstaller);
    assert_eq!(boot_cfg.active_slot, SLOT_A);
    assert_eq!(boot_cfg.slot_a_version, "1.0.0");
    assert_eq!(boot_cfg.default_lang, Language::Korean);
}
