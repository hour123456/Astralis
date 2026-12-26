//! Shared block-device handles, VFS mounting (`/`, `/boot`, `/cdrom`, `/tmp`, `/proc`, `/dev`),
//! and `astralis-updater` `BootSlotStorage` implementation backed by contiguous FAT32 + LBA 34 ASTB.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;

use aero_installer::extract_initrd_file;
use astralis_abi::{
    BlockDevice, BootMode, CpuInfo, HalError, PciDeviceSummary, SpinLock, StorageBus,
    StorageDeviceInfo, SLOT_B,
};
use astralis_fs::{
    AstralisFs, Fat32Fs, FileSystem, Iso9660Fs, MemFs, Vfs, MOUNT_BOOT, MOUNT_CDROM, MOUNT_DEV,
    MOUNT_PROC, MOUNT_ROOT, MOUNT_TMP,
};
use astralis_updater::{
    patch_bios_boot_header, BiosSlotUpdate, BootSlotStorage, SlotPayloadKind, SlotWriteLocation,
    UpdateError, BIOS_BOOT_HEADER_MAGIC, BIOS_BOOT_HEADER_OFFSET,
};
use drivers_storage::partition::{try_parse_partitions, PartitionBlockDevice, PartitionKind};
use drivers_storage::StorageManager;
use kernel_arch::apic;
use kernel_arch::smp;

/// Thread-safe handle to a single [`drivers_storage::StorageDevice`] inside a shared [`StorageManager`].
#[derive(Clone)]
pub struct ManagedBlockDevice {
    storage: Arc<SpinLock<StorageManager>>,
    index: usize,
}

impl ManagedBlockDevice {
    pub fn new(storage: Arc<SpinLock<StorageManager>>, index: usize) -> Self {
        Self { storage, index }
    }
}

impl BlockDevice for ManagedBlockDevice {
    fn info(&self) -> StorageDeviceInfo {
        let mgr = self.storage.lock();
        mgr.get(self.index)
            .map(|d| d.info())
            .unwrap_or_default()
    }

    fn sector_size(&self) -> usize {
        let mgr = self.storage.lock();
        mgr.get(self.index).map(|d| d.sector_size()).unwrap_or(512)
    }

    fn sector_count(&self) -> u64 {
        let mgr = self.storage.lock();
        mgr.get(self.index).map(|d| d.sector_count()).unwrap_or(0)
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        let mut mgr = self.storage.lock();
        let dev = mgr.get_mut(self.index).ok_or(HalError::NoDevice)?;
        dev.read_sectors(lba, buf)
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        let mut mgr = self.storage.lock();
        let dev = mgr.get_mut(self.index).ok_or(HalError::NoDevice)?;
        dev.write_sectors(lba, buf)
    }

    fn flush(&mut self) -> Result<(), HalError> {
        let mut mgr = self.storage.lock();
        let dev = mgr.get_mut(self.index).ok_or(HalError::NoDevice)?;
        dev.flush()
    }

    fn is_read_only(&self) -> bool {
        let mgr = self.storage.lock();
        mgr.get(self.index)
            .map(|d| d.is_read_only())
            .unwrap_or(true)
    }
}

/// Geometry of the mounted installed Astralis OS disk (GPT dual-boot layout).
#[derive(Debug, Clone, Copy)]
pub struct InstalledDiskInfo {
    pub disk_index: usize,
    pub esp_start_lba: u64,
    pub esp_sectors: u64,
    pub root_start_lba: u64,
    pub root_sectors: u64,
    pub bios_boot_lba: Option<u64>,
}

/// Outcome of initial VFS filesystem discovery and mounting.
pub struct MountedVfsSummary {
    pub vfs: Vfs,
    pub installed_disk: Option<InstalledDiskInfo>,
    pub cdrom_mounted: bool,
    pub root_is_astralisfs: bool,
    pub boot_esp_mounted: bool,
}

/// Builds and mounts `/`, `/boot`, `/cdrom`, `/tmp`, `/proc`, and `/dev` into a unified [`Vfs`].
pub fn mount_all_filesystems(
    storage: &Arc<SpinLock<StorageManager>>,
    boot_mode: BootMode,
    initrd_bytes: &[u8],
    cpu_info: &CpuInfo,
    pci_summaries: &[PciDeviceSummary],
) -> MountedVfsSummary {
    let mut vfs = Vfs::new();
    let devices = storage.lock().list_devices();

    // 1. Mount /tmp (writable MemFs).
    let _ = vfs.mount(MOUNT_TMP, Box::new(MemFs::new("tmp")));

    // 2. Mount /dev with /null, /zero, and discovered block device entries.
    let mut devfs = MemFs::new_devfs();
    for dev in &devices {
        let dev_path = format!("/{}", dev.name);
        let meta = format!(
            "name={}\nmodel={}\nbus={:?}\nsector_size={}\ntotal_sectors={}\ncapacity_mib={}\nread_only={}\n",
            dev.name,
            dev.model,
            dev.bus,
            dev.sector_size,
            dev.total_sectors,
            dev.capacity_mib(),
            dev.read_only
        );
        let _ = devfs.write_file(&dev_path, meta.as_bytes());
    }
    let _ = vfs.mount(MOUNT_DEV, Box::new(devfs));

    // 3. Mount /proc with dynamic live telemetry providers (/proc/cpuinfo, /proc/meminfo, /proc/pci, /proc/uptime).
    let mut procfs = MemFs::new_procfs();
    let cpu_clone = cpu_info.clone();
    let _ = procfs.register_dynamic_file(
        "/cpuinfo",
        Box::new(move || {
            let online = smp::online_cpu_count();
            let text = format!(
                "vendor_id\t: {}\nmodel name\t: {}\ncpu family\t: {}\nmodel\t\t: {}\nstepping\t: {}\nphysical cores\t: {}\nlogical cores\t: {}\nonline cores\t: {}\ncpu MHz\t\t: {}\ntsc MHz\t\t: {}\nflags\t\t: sse2{}{}{}{}{}{}{}{}\n",
                cpu_clone.vendor,
                cpu_clone.brand,
                cpu_clone.family,
                cpu_clone.model,
                cpu_clone.stepping,
                cpu_clone.physical_cores,
                cpu_clone.logical_cores,
                online,
                cpu_clone.base_freq_mhz,
                cpu_clone.tsc_freq_mhz,
                if cpu_clone.has_sse42 { " sse4_2" } else { "" },
                if cpu_clone.has_avx { " avx" } else { "" },
                if cpu_clone.has_avx2 { " avx2" } else { "" },
                if cpu_clone.has_aes_ni { " aes" } else { "" },
                if cpu_clone.has_x2apic { " x2apic" } else { "" },
                if cpu_clone.has_pat { " pat" } else { "" },
                if cpu_clone.has_smep { " smep" } else { "" },
                if cpu_clone.has_nx { " nx" } else { "" },
            );
            Ok(text.into_bytes())
        }),
    );

    let _ = procfs.register_dynamic_file(
        "/meminfo",
        Box::new(|| {
            let m = kernel_mm::memory_stats();
            let text = format!(
                "MemTotal:       {} kB\nMemUsable:      {} kB\nMemUsed:        {} kB\nMemFree:        {} kB\nKernelHeapUsed: {} kB\nKernelHeapCap:  {} kB\nPageSize:       {} B\n",
                m.total_bytes / 1024,
                m.usable_bytes / 1024,
                m.used_bytes / 1024,
                m.free_bytes / 1024,
                m.kernel_heap_used / 1024,
                m.kernel_heap_total / 1024,
                m.page_size,
            );
            Ok(text.into_bytes())
        }),
    );

    let pci_clone = pci_summaries.to_vec();
    let _ = procfs.register_dynamic_file(
        "/pci",
        Box::new(move || {
            let mut out = String::new();
            for p in &pci_clone {
                out.push_str(&format!(
                    "{:02x}:{:02x}.{} {:04x}:{:04x} [{:02x}:{:02x}:{:02x}] {}\n",
                    p.bus,
                    p.device,
                    p.function,
                    p.vendor_id,
                    p.device_id,
                    p.class_code,
                    p.subclass,
                    p.prog_if,
                    p.description,
                ));
            }
            Ok(out.into_bytes())
        }),
    );

    let _ = procfs.register_dynamic_file(
        "/uptime",
        Box::new(|| {
            let ms = apic::uptime_ms();
            let text = format!("{}.{:03}\n", ms / 1000, ms % 1000);
            Ok(text.into_bytes())
        }),
    );

    let _ = procfs.register_dynamic_file(
        "/version",
        Box::new(|| Ok(b"Astralis OS 1.0.0 (x86_64) pure-Rust micro-monolithic kernel\n".to_vec())),
    );
    let _ = vfs.mount(MOUNT_PROC, Box::new(procfs));

    // 4. Probe optical drives first, then all block devices for ISO-9660 -> mount at /cdrom.
    let mut cdrom_mounted = false;
    for pass in 0..2 {
        if cdrom_mounted {
            break;
        }
        for (idx, dev) in devices.iter().enumerate() {
            let is_optical = matches!(dev.bus, StorageBus::Satapi | StorageBus::Atapi);
            if (pass == 0 && !is_optical) || (pass == 1 && is_optical) {
                continue;
            }
            if dev.total_sectors < 20 {
                continue;
            }
            let handle = ManagedBlockDevice::new(Arc::clone(storage), idx);
            if let Ok(iso_fs) = Iso9660Fs::mount(handle) {
                if vfs.mount(MOUNT_CDROM, Box::new(iso_fs)).is_ok() {
                    cdrom_mounted = true;
                    break;
                }
            }
        }
    }

    // 5. Discover installed GPT disk (ESP + AstralisRoot) when in InstalledDisk mode (or check passively).
    let mut installed_disk: Option<InstalledDiskInfo> = None;
    let mut root_is_astralisfs = false;
    let mut boot_esp_mounted = false;

    if boot_mode == BootMode::InstalledDisk {
        if let Some(info) = find_installed_astralis_disk(storage, &devices) {
            let root_handle = ManagedBlockDevice::new(Arc::clone(storage), info.disk_index);
            if let Ok(root_part) =
                PartitionBlockDevice::new(root_handle, info.root_start_lba, info.root_sectors)
            {
                if let Ok(afs) = AstralisFs::mount(root_part) {
                    if vfs.mount(MOUNT_ROOT, Box::new(afs)).is_ok() {
                        root_is_astralisfs = true;
                    }
                }
            }

            let esp_handle = ManagedBlockDevice::new(Arc::clone(storage), info.disk_index);
            if let Ok(esp_part) =
                PartitionBlockDevice::new(esp_handle, info.esp_start_lba, info.esp_sectors)
            {
                if let Ok(fat) = Fat32Fs::mount(esp_part) {
                    if vfs.mount(MOUNT_BOOT, Box::new(fat)).is_ok() {
                        boot_esp_mounted = true;
                    }
                }
            }

            installed_disk = Some(info);
        }
    }

    // 6. Mount writable Live MemFs at `/` whenever AstralisFS root was not mounted.
    if !root_is_astralisfs {
        let mut live_root = build_live_root_memfs(initrd_bytes);
        if cdrom_mounted && !live_root.exists("/updates/astralis-1.0.1.aupd") {
            if let Ok(aupd) = vfs
                .read_file("/cdrom/ASTRALIS/UPDATES/astralis-1.0.1.aupd")
                .or_else(|_| vfs.read_file("/cdrom/ASTRALIS/UPDATES/ASTRALIS_1_0_1.AUPD"))
            {
                let _ = live_root.create_dir_all("/updates");
                let _ = live_root.write_file("/updates/astralis-1.0.1.aupd", &aupd);
            }
        }
        let _ = vfs.mount(MOUNT_ROOT, Box::new(live_root));
    }

    MountedVfsSummary {
        vfs,
        installed_disk,
        cdrom_mounted,
        root_is_astralisfs,
        boot_esp_mounted,
    }
}

/// Scans non-optical 512-byte disks for a GPT Astralis OS installation (ESP + AstralisFS Root).
pub fn find_installed_astralis_disk(
    storage: &Arc<SpinLock<StorageManager>>,
    devices: &[StorageDeviceInfo],
) -> Option<InstalledDiskInfo> {
    for (idx, dev) in devices.iter().enumerate() {
        if matches!(dev.bus, StorageBus::Satapi | StorageBus::Atapi) || dev.sector_size != 512 {
            continue;
        }
        let mut handle = ManagedBlockDevice::new(Arc::clone(storage), idx);
        let Ok(tbl) = try_parse_partitions(&mut handle) else {
            continue;
        };
        let esp = tbl.entries.iter().find(|p| p.kind == PartitionKind::EfiSystem);
        let root = tbl
            .entries
            .iter()
            .find(|p| p.kind == PartitionKind::AstralisRoot);
        let bios = tbl.entries.iter().find(|p| p.kind == PartitionKind::BiosBoot);
        if let (Some(esp), Some(root)) = (esp, root) {
            return Some(InstalledDiskInfo {
                disk_index: idx,
                esp_start_lba: esp.start_lba,
                esp_sectors: esp.sector_count,
                root_start_lba: root.start_lba,
                root_sectors: root.sector_count,
                bios_boot_lba: bios.map(|b| b.start_lba),
            });
        }
    }
    None
}

/// Constructs a clean writable Live-mode root filesystem populated with `/etc/*`,
/// bilingual user welcome guides, and the embedded signed `.aupd` sample update.
fn build_live_root_memfs(initrd_bytes: &[u8]) -> MemFs {
    let mut fs = MemFs::with_options("memfs", "AstralisLive", 32 * 1024 * 1024, false);
    let _ = fs.create_dir_all("/etc");
    let _ = fs.create_dir_all("/system");
    let _ = fs.create_dir_all("/apps");
    let _ = fs.create_dir_all("/updates");
    let _ = fs.create_dir_all("/var/log");
    let _ = fs.create_dir_all("/users/user/Desktop");
    let _ = fs.create_dir_all("/users/user/Documents");

    let os_release = extract_initrd_file(initrd_bytes, "etc/os-release")
        .unwrap_or(b"NAME=\"Astralis OS\"\nVERSION=\"1.0.0\"\nARCH=\"x86_64\"\n");
    let _ = fs.write_file("/etc/os-release", os_release);

    let version_txt = extract_initrd_file(initrd_bytes, "etc/version.txt").unwrap_or(b"1.0.0\n");
    let _ = fs.write_file("/etc/version.txt", version_txt);
    let _ = fs.write_file("/etc/hostname", b"ASTRALIS-LIVE\n");

    let welcome_ko = concat!(
        "Astralis OS 1.0 (Aero) 라이브 환경에 오신 것을 환영합니다!\n\n",
        "- 파일 탐색기, 터미널, 작업 관리자, 장치 관리자, 제어판, 메모장(한글 2벌식), 계산기를 바로 체험할 수 있습니다.\n",
        "- 하드 디스크에 영구 설치하면 UEFI + Legacy BIOS 듀얼 부팅과 A/B 안전 자동 업데이트를 사용할 수 있습니다.\n"
    );
    let welcome_en = concat!(
        "Welcome to Astralis OS 1.0 (Aero) Live Desktop!\n\n",
        "- Explore File Explorer, Terminal, Task Manager, Device Manager, Control Panel, Notepad (Korean 2-Beolsik), and Calculator.\n",
        "- Install to disk for persistent UEFI + Legacy BIOS dual boot and Ed25519-signed A/B atomic updates.\n"
    );
    let _ = fs.write_file("/users/user/Documents/환영합니다.txt", welcome_ko.as_bytes());
    let _ = fs.write_file("/users/user/Documents/Welcome.txt", welcome_en.as_bytes());

    if let Some(aupd) = extract_initrd_file(initrd_bytes, "payload/update_v1.0.1.aupd") {
        let _ = fs.write_file("/updates/astralis-1.0.1.aupd", aupd);
    }

    fs
}

/// Real `astralis-updater` [`BootSlotStorage`] implementation targeting the live mounted
/// `/boot` FAT32 ESP (`write_file_contiguous`) and the installed disk's LBA 34 `ASTB` header.
pub struct KernelBootSlotStorage<'a> {
    vfs: &'a mut Vfs,
    storage: &'a Arc<SpinLock<StorageManager>>,
    disk: InstalledDiskInfo,
}

impl<'a> KernelBootSlotStorage<'a> {
    pub fn new(
        vfs: &'a mut Vfs,
        storage: &'a Arc<SpinLock<StorageManager>>,
        disk: InstalledDiskInfo,
    ) -> Self {
        Self { vfs, storage, disk }
    }

    fn slot_dir_vfs(slot: u8) -> &'static str {
        if slot == SLOT_B {
            "/boot/ASTRALIS/SLOT_B"
        } else {
            "/boot/ASTRALIS/SLOT_A"
        }
    }
}

impl BootSlotStorage for KernelBootSlotStorage<'_> {
    fn read_boot_cfg(&mut self) -> Result<String, UpdateError> {
        let bytes = self
            .vfs
            .read_file("/boot/ASTRALIS/BOOT.CFG")
            .map_err(|e| UpdateError::StorageIo(format!("read /boot/ASTRALIS/BOOT.CFG: {e}")))?;
        core::str::from_utf8(&bytes)
            .map(|s| s.to_string())
            .map_err(|_| UpdateError::StorageIo(String::from("BOOT.CFG is not valid UTF-8")))
    }

    fn write_boot_cfg_atomic(&mut self, contents: &str) -> Result<(), UpdateError> {
        let _ = self.vfs.create_dir_all("/boot/ASTRALIS");
        self.vfs
            .write_file("/boot/ASTRALIS/BOOT.CFG", contents.as_bytes())
            .map_err(|e| UpdateError::StorageIo(format!("write /boot/ASTRALIS/BOOT.CFG: {e}")))?;
        self.vfs
            .sync()
            .map_err(|e| UpdateError::StorageIo(format!("sync /boot: {e}")))?;
        Ok(())
    }

    fn write_slot_file(
        &mut self,
        slot: u8,
        kind: SlotPayloadKind,
        data: &[u8],
    ) -> Result<Option<SlotWriteLocation>, UpdateError> {
        let dir = Self::slot_dir_vfs(slot);
        self.vfs
            .create_dir_all(dir)
            .map_err(|e| UpdateError::StorageIo(format!("create_dir_all {dir}: {e}")))?;

        let path = kind.vfs_path(slot);
        let rel_lba = self
            .vfs
            .write_file_contiguous(path, data)
            .map_err(|e| UpdateError::StorageIo(format!("write_file_contiguous {path}: {e}")))?;
        self.vfs
            .sync()
            .map_err(|e| UpdateError::StorageIo(format!("sync after writing {path}: {e}")))?;

        let abs_lba = self
            .disk
            .esp_start_lba
            .checked_add(rel_lba)
            .ok_or_else(|| UpdateError::StorageIo(String::from("disk LBA overflow")))?;
        let byte_len = u32::try_from(data.len())
            .map_err(|_| UpdateError::StorageIo(String::from("slot file exceeds u32::MAX")))?;

        Ok(Some(SlotWriteLocation {
            start_lba: abs_lba,
            byte_len,
        }))
    }

    fn remove_slot_file(&mut self, slot: u8, kind: SlotPayloadKind) -> Result<(), UpdateError> {
        let path = kind.vfs_path(slot);
        let _ = self.vfs.remove(path);
        Ok(())
    }

    fn update_bios_header(&mut self, update: &BiosSlotUpdate) -> Result<(), UpdateError> {
        let bios_lba = self.disk.bios_boot_lba.unwrap_or(34);
        let mut raw_disk = ManagedBlockDevice::new(Arc::clone(self.storage), self.disk.disk_index);
        let mut sec = [0u8; 512];
        if raw_disk.read_sectors(bios_lba, &mut sec).is_err() {
            return Ok(());
        }
        // Only patch if a valid Legacy BIOS ASTB Stage 2 header is installed at bios_lba.
        if sec[BIOS_BOOT_HEADER_OFFSET..BIOS_BOOT_HEADER_OFFSET + 4] != BIOS_BOOT_HEADER_MAGIC {
            return Ok(());
        }
        patch_bios_boot_header(&mut sec, update)?;
        raw_disk
            .write_sectors(bios_lba, &sec)
            .map_err(|e| UpdateError::StorageIo(format!("write LBA {bios_lba} ASTB: {e}")))?;
        raw_disk
            .flush()
            .map_err(|e| UpdateError::StorageIo(format!("flush LBA {bios_lba} ASTB: {e}")))?;
        Ok(())
    }
}

/// Preserves the running `INITRD.IMG` into `target_slot` (`SLOT_A` or `SLOT_B`) contiguously
/// and updates the Legacy BIOS `ASTB` header when a kernel-only `.aupd` update omits an initrd,
/// ensuring Korean fonts and payloads remain available after rebooting into the updated slot.
pub fn preserve_initrd_in_slot(
    vfs: &mut Vfs,
    storage: &Arc<SpinLock<StorageManager>>,
    disk: InstalledDiskInfo,
    boot_cfg: &astralis_abi::BootSlotConfig,
    target_slot: u8,
    initrd_bytes: &[u8],
) -> Result<Option<SlotWriteLocation>, UpdateError> {
    if initrd_bytes.is_empty() {
        return Ok(None);
    }
    let mut slot_storage = KernelBootSlotStorage::new(vfs, storage, disk);
    let loc = slot_storage.write_slot_file(target_slot, SlotPayloadKind::Initrd, initrd_bytes)?;
    if let Some(iloc) = loc {
        let bios_upd = BiosSlotUpdate {
            active_slot: boot_cfg.active_slot,
            pending_slot: boot_cfg.pending_slot,
            boot_attempts: boot_cfg.boot_attempts,
            updated_slot: Some(target_slot),
            kernel_location: None,
            initrd_location: Some(iloc),
            clear_initrd: false,
        };
        let _ = slot_storage.update_bios_header(&bios_upd);
    }
    Ok(loc)
}
