//! Complete Astralis OS Kernel Runtime: Hardware Discovery, VFS/Storage, A/B Boot Confirmation,
//! Aero Installer, Aero Desktop Shell + 7 Built-In Apps, Signed Auto-Update, and COM1 Automation.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use aero_apps::{AppAction, AppContext, AppInstance, AppKind, DEFAULT_OFFLINE_AUPD_PATH};
use aero_desktop::{AeroDesktop, DesktopAppId, DesktopEvent, DesktopStatusInfo, WindowId};
use aero_installer::{
    extract_initrd_file, install_to_disk, theme_config_key, write_oobe_config_to_disk,
    AeroInstaller, InstallConfig, InstallPayload, InstallerAction, InstallerStep,
};
use astralis_abi::{
    slot_name, AeroThemeColor, BootInfo, BootMode, BootSlotConfig, HardwareInventory, InputEvent,
    Language, NetworkDevice, SpinLock, StorageDeviceInfo, UpdateStatus, SLOT_B,
};
use astralis_font::FontRenderer;
use astralis_fs::{Fat32Fs, FileSystem, Vfs, MOUNT_BOOT};
use astralis_updater::{
    apply_verified_aupd, confirm_boot_for_slot, is_newer_version, parse_manifest_and_check,
    AupdPackage, ASTRALIS_UPDATE_PUBKEY,
};
use drivers_audio::AudioManager;
use drivers_gpu::GpuManager;
use drivers_net::{probe_pci_nics, NetStack, NicDriver};
use drivers_platform::PlatformState;
use drivers_storage::partition::PartitionBlockDevice;
use drivers_storage::StorageManager;
use kernel_arch::apic;
use kernel_arch::cpu;
use kernel_arch::serial_println;
use kernel_arch::smp;
use kernel_mm::SmbiosInfo;
use kernel_sched::{self, klog_info, klog_warn, Priority, ProcessId};

use crate::config::{
    load_system_settings, save_theme_settings, save_user_language, SystemSettings,
};
use crate::interrupts;
use crate::serial_cmd::{SerialCommand, SerialCommandReader};
use crate::storage::{
    find_installed_astralis_disk, mount_all_filesystems, preserve_initrd_in_slot,
    InstalledDiskInfo, KernelBootSlotStorage, ManagedBlockDevice,
};

/// Default logical screen width when booting headless without a GOP/VBE/GPU mode.
const FALLBACK_WIDTH: u32 = 1280;
/// Default logical screen height when booting headless without a GOP/VBE/GPU mode.
const FALLBACK_HEIGHT: u32 = 800;

/// Active top-level UI shell mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenMode {
    Installer,
    Desktop,
}

/// Dummy entry point registered for logical kernel system service tasks in `kernel-sched`.
fn system_service_stub() {}

/// Maps `aero-desktop`'s [`DesktopAppId`] 1:1 to `aero-apps`'s [`AppKind`].
fn desktop_to_app_kind(id: DesktopAppId) -> AppKind {
    match id {
        DesktopAppId::Explorer => AppKind::Explorer,
        DesktopAppId::Terminal => AppKind::Terminal,
        DesktopAppId::TaskManager => AppKind::TaskManager,
        DesktopAppId::DeviceManager => AppKind::DeviceManager,
        DesktopAppId::ControlPanel => AppKind::ControlPanel,
        DesktopAppId::AutoUpdate => AppKind::AutoUpdate,
        DesktopAppId::Notepad => AppKind::Notepad,
        DesktopAppId::Calculator => AppKind::Calculator,
    }
}

/// Maps `aero-apps`'s [`AppKind`] 1:1 to `aero-desktop`'s [`DesktopAppId`].
fn app_kind_to_desktop(kind: AppKind) -> DesktopAppId {
    match kind {
        AppKind::Explorer => DesktopAppId::Explorer,
        AppKind::Terminal => DesktopAppId::Terminal,
        AppKind::TaskManager => DesktopAppId::TaskManager,
        AppKind::DeviceManager => DesktopAppId::DeviceManager,
        AppKind::ControlPanel => DesktopAppId::ControlPanel,
        AppKind::AutoUpdate => DesktopAppId::AutoUpdate,
        AppKind::Notepad => DesktopAppId::Notepad,
        AppKind::Calculator => DesktopAppId::Calculator,
    }
}

/// Parses an app name from serial `OPEN_APP <name>` into [`DesktopAppId`].
fn parse_app_name(raw: &str) -> Option<DesktopAppId> {
    let key = raw.trim();
    if key.eq_ignore_ascii_case("explorer") || key.eq_ignore_ascii_case("files") {
        Some(DesktopAppId::Explorer)
    } else if key.eq_ignore_ascii_case("terminal") || key.eq_ignore_ascii_case("term") {
        Some(DesktopAppId::Terminal)
    } else if key.eq_ignore_ascii_case("taskmgr") || key.eq_ignore_ascii_case("task") {
        Some(DesktopAppId::TaskManager)
    } else if key.eq_ignore_ascii_case("devmgr") || key.eq_ignore_ascii_case("device") {
        Some(DesktopAppId::DeviceManager)
    } else if key.eq_ignore_ascii_case("control") || key.eq_ignore_ascii_case("control_panel") {
        Some(DesktopAppId::ControlPanel)
    } else if key.eq_ignore_ascii_case("update")
        || key.eq_ignore_ascii_case("autoupdate")
        || key.eq_ignore_ascii_case("auto_update")
    {
        Some(DesktopAppId::AutoUpdate)
    } else if key.eq_ignore_ascii_case("notepad") || key.eq_ignore_ascii_case("editor") {
        Some(DesktopAppId::Notepad)
    } else if key.eq_ignore_ascii_case("calc") || key.eq_ignore_ascii_case("calculator") {
        Some(DesktopAppId::Calculator)
    } else {
        None
    }
}

/// Complete live kernel runtime owning all drivers, filesystems, Aero UI shells, and apps.
pub struct KernelRuntime {
    boot_info: BootInfo,
    initrd_bytes: &'static [u8],
    font: FontRenderer<'static>,
    platform: PlatformState,
    gpu: GpuManager,
    storage: Arc<SpinLock<StorageManager>>,
    installed_disk: Option<InstalledDiskInfo>,
    boot_esp_mounted: bool,
    root_is_astralisfs: bool,
    vfs: Vfs,
    net: Option<NetStack<NicDriver>>,
    audio: AudioManager,
    hw: HardwareInventory,
    boot_cfg: BootSlotConfig,
    os_version: String,
    settings: SystemSettings,
    update_status: UpdateStatus,
    screen_mode: ScreenMode,
    installer: Option<Box<AeroInstaller>>,
    last_installed_disk_idx: Option<usize>,
    desktop: Box<AeroDesktop>,
    apps: BTreeMap<WindowId, AppInstance>,
    status: DesktopStatusInfo,
    width: u32,
    height: u32,
    available_resolutions: Vec<(u32, u32)>,
    backbuffer: Vec<u32>,
    serial_cmd: SerialCommandReader,
    tick: u64,
    dirty: bool,
}

impl KernelRuntime {
    /// Performs full platform, driver, storage, network, audio, VFS, font, and UI bring-up.
    pub fn initialize(boot_info: BootInfo) -> Box<Self> {
        let hhdm_offset = boot_info.hhdm_offset;

        // 1. CPUID detection + SMBIOS DDR3/4/5 DIMM telemetry.
        let cpu_report = cpu::detect_cpu_report();
        let smbios = unsafe { SmbiosInfo::parse_from_phys(boot_info.smbios_eps_phys, hhdm_offset) };
        let dimms = smbios.as_ref().map(|s| s.dimms.clone()).unwrap_or_default();

        // 2. Initial display geometry from BootInfo (updated after GPU probe).
        let init_w = if boot_info.framebuffer.is_valid() {
            boot_info.framebuffer.width
        } else {
            FALLBACK_WIDTH
        };
        let init_h = if boot_info.framebuffer.is_valid() {
            boot_info.framebuffer.height
        } else {
            FALLBACK_HEIGHT
        };

        // 3. Platform bring-up: ACPI (MADT/MCFG/FADT/HPET), PCIe/PCI scan, RTC, PS/2, vmmouse, USB HID.
        let mut platform =
            unsafe { PlatformState::init(boot_info.acpi_rsdp_phys, hhdm_offset, init_w, init_h) };

        // 4. APIC/x2APIC, IOAPIC IRQ1/IRQ12 routing, HPET/TSC timer calibration, and bounded SMP bring-up.
        let (timer_cal, x2apic_on, online_cores) =
            interrupts::init_apic_timers_and_smp(platform.acpi.as_ref(), hhdm_offset);

        // Refresh CPU info with calibrated TSC frequency.
        let mut cpu_info = cpu_report.info;
        if timer_cal.tsc_hz > 0 {
            cpu_info.tsc_freq_mhz = (timer_cal.tsc_hz / 1_000_000) as u32;
            if cpu_info.base_freq_mhz == 0 {
                cpu_info.base_freq_mhz = cpu_info.tsc_freq_mhz;
            }
        }

        // 5. Initialize kernel scheduler and register core OS system tasks.
        kernel_sched::init(online_cores.max(1));
        kernel_sched::set_current_core_fn(smp::current_cpu_index);
        for &(name, prio) in &[
            ("kernel", Priority::Realtime),
            ("aero-dwm", Priority::High),
            ("driver-mgr", Priority::High),
            ("storage-d", Priority::Normal),
            ("net-stack", Priority::Normal),
            ("updater-d", Priority::Low),
            ("klog", Priority::Low),
        ] {
            let _ = kernel_sched::spawn_kernel_task(name, prio, system_service_stub);
        }
        // Dispatch initial tick so scheduler telemetry starts active immediately.
        let _ = kernel_sched::on_timer_tick(0, apic::uptime_ms());

        let _ = klog_info!(
            "boot",
            "Astralis OS 1.0.0 booted via {} ({}, slot={}, fallback={})",
            boot_info.firmware.as_str(),
            boot_info.boot_mode.as_str(),
            slot_name(boot_info.active_slot),
            boot_info.fallback_triggered
        );
        let _ = klog_info!(
            "arch",
            "CPU: {} ({}P/{}L, {} online, x2APIC={}, timer={:?}, TSC={} MHz)",
            cpu_info.brand,
            cpu_info.physical_cores,
            cpu_info.logical_cores,
            online_cores,
            x2apic_on,
            timer_cal.source,
            cpu_info.tsc_freq_mhz
        );

        // 6. GPU / Display bring-up (VMware SVGA II -> Bochs BGA -> GOP/VBE + PAT WC).
        let gpu = GpuManager::probe_all(&boot_info, &platform.pci_devices, hhdm_offset);
        let (width, height) = gpu
            .current_mode()
            .map(|m| (m.width.max(640), m.height.max(480)))
            .unwrap_or((init_w.max(640), init_h.max(480)));
        platform.set_screen_size(width, height);

        let mut available_resolutions: Vec<(u32, u32)> = gpu
            .supported_modes()
            .into_iter()
            .map(|m| (m.width, m.height))
            .collect();
        if available_resolutions.is_empty() {
            available_resolutions.push((width, height));
        }

        // 7. Storage bring-up (NVMe, SATA AHCI/SATAPI, Legacy IDE/ATAPI).
        let storage_mgr =
            unsafe { StorageManager::discover_all(&platform.pci_devices, hhdm_offset) };
        let storage_infos = storage_mgr.list_devices();
        let installable_disks = storage_mgr.installable_disks();
        let storage = Arc::new(SpinLock::new(storage_mgr));

        // 8. Network bring-up (e1000/e1000e, RTL8168, VMXNET3) + bounded non-blocking DHCP probe.
        let mut nics = probe_pci_nics(&platform.pci_devices);
        let mut net_stack: Option<NetStack<NicDriver>> = None;
        let mut net_devices_info = Vec::new();
        if !nics.is_empty() {
            let primary_nic = nics.remove(0);
            let mut stack = NetStack::new(primary_nic);
            if stack.device().link_up() {
                match stack.configure_dhcp(1_200) {
                    Ok(lease) => {
                        let ip = lease.ip_addr;
                        let _ = klog_info!(
                            "net",
                            "DHCP lease acquired: {}.{}.{}.{}",
                            ip[0],
                            ip[1],
                            ip[2],
                            ip[3]
                        );
                    }
                    Err(e) => {
                        let _ = klog_warn!("net", "DHCP probe skipped/timed out: {:?}", e);
                    }
                }
            }
            net_devices_info.push(stack.info());
            for extra in &nics {
                net_devices_info.push(extra.info());
            }
            net_stack = Some(stack);
        }

        // 9. Audio bring-up (Intel HDA + PC Speaker fallback) + non-blocking startup chime.
        let mut audio = AudioManager::discover(&platform.pci_devices, hhdm_offset);
        let audio_infos = audio.devices();
        let _ = audio.trigger_startup_chime();

        // 10. Resolve static INITRD.IMG slice via HHDM.
        let mut initrd_bytes: &'static [u8] =
            if boot_info.initrd_phys != 0 && boot_info.initrd_len > 0 {
                let ptr = hhdm_offset.wrapping_add(boot_info.initrd_phys) as *const u8;
                unsafe { core::slice::from_raw_parts(ptr, boot_info.initrd_len) }
            } else {
                &[]
            };

        // 11. Mount VFS (`/`, `/boot`, `/cdrom`, `/tmp`, `/proc`, `/dev`).
        let pci_summaries = platform.pci_summaries();
        let mounted = mount_all_filesystems(
            &storage,
            boot_info.boot_mode,
            initrd_bytes,
            &cpu_info,
            &pci_summaries,
        );
        let mut vfs = mounted.vfs;
        let installed_disk = mounted.installed_disk;
        let boot_esp_mounted = mounted.boot_esp_mounted;
        let root_is_astralisfs = mounted.root_is_astralisfs;

        // Fallback: if booting InstalledDisk without bootloader-provided initrd, load INITRD.IMG from ESP.
        if initrd_bytes.is_empty() && boot_esp_mounted {
            let slot_path = if boot_info.active_slot == SLOT_B {
                "/boot/ASTRALIS/SLOT_B/INITRD.IMG"
            } else {
                "/boot/ASTRALIS/SLOT_A/INITRD.IMG"
            };
            if let Ok(loaded) = vfs
                .read_file(slot_path)
                .or_else(|_| vfs.read_file("/boot/ASTRALIS/SLOT_A/INITRD.IMG"))
            {
                if !loaded.is_empty() {
                    initrd_bytes = Box::leak(loaded.into_boxed_slice());
                }
            }
        }

        // 12. Load anti-aliased Korean/English font atlas (`astralis_font.afnt`) from INITRD.IMG.
        let font = match extract_initrd_file(initrd_bytes, "astralis_font.afnt") {
            Some(afnt_slice) => {
                let _ = klog_info!(
                    "font",
                    "Loaded astralis_font.afnt ({} bytes) from INITRD.IMG",
                    afnt_slice.len()
                );
                FontRenderer::from_bytes_or_fallback(afnt_slice)
            }
            None => {
                let _ = klog_warn!(
                    "font",
                    "astralis_font.afnt not in INITRD; using built-in 8x16 fallback font"
                );
                FontRenderer::fallback()
            }
        };

        // 13. Load `/boot/ASTRALIS/BOOT.CFG`, derive active version, and confirm pending A/B boot!
        let mut boot_cfg = if boot_esp_mounted {
            vfs.read_file("/boot/ASTRALIS/BOOT.CFG")
                .ok()
                .and_then(|b| core::str::from_utf8(&b).ok().and_then(|s| BootSlotConfig::parse(s).ok()))
                .unwrap_or_else(|| BootSlotConfig {
                    active_slot: boot_info.active_slot,
                    boot_mode: boot_info.boot_mode,
                    default_lang: boot_info.language(),
                    ..BootSlotConfig::default()
                })
        } else {
            BootSlotConfig {
                active_slot: boot_info.active_slot,
                boot_mode: boot_info.boot_mode,
                default_lang: boot_info.language(),
                ..BootSlotConfig::default()
            }
        };

        if boot_info.boot_mode == BootMode::InstalledDisk
            && boot_esp_mounted
            && boot_cfg.pending_slot.is_some()
        {
            if let Some(disk_info) = installed_disk {
                let mut slot_storage = KernelBootSlotStorage::new(&mut vfs, &storage, disk_info);
                match confirm_boot_for_slot(&mut slot_storage, &mut boot_cfg, boot_info.active_slot)
                {
                    Ok(true) => {
                        let promoted_ver =
                            boot_cfg.version_for_slot(boot_cfg.active_slot).to_string();
                        serial_println!(
                            "[ASTRALIS] BOOT_CONFIRMED slot={} version={}",
                            slot_name(boot_cfg.active_slot),
                            promoted_ver
                        );
                        let _ = klog_info!(
                            "updater",
                            "Confirmed healthy boot on SLOT_{} (v{})",
                            slot_name(boot_cfg.active_slot),
                            promoted_ver
                        );
                        // Sync /etc/version.txt & /etc/os-release to promoted version.
                        if root_is_astralisfs {
                            let ver_line = format!("{promoted_ver}\n");
                            let _ = vfs.write_file("/etc/version.txt", ver_line.as_bytes());
                            let os_rel = format!(
                                "NAME=\"Astralis OS\"\nVERSION=\"{promoted_ver}\"\nARCH=\"x86_64\"\n"
                            );
                            let _ = vfs.write_file("/etc/os-release", os_rel.as_bytes());
                            let _ = vfs.sync();
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let _ = klog_warn!("updater", "Boot confirmation error: {}", e);
                    }
                }
            }
        }

        let os_version = boot_cfg.version_for_slot(boot_info.active_slot).to_string();

        // 14. Restore persistent `/etc/{user,theme,update}.cfg` on InstalledDisk.
        let settings = if boot_info.boot_mode == BootMode::InstalledDisk {
            load_system_settings(&mut vfs, boot_cfg.default_lang)
        } else {
            SystemSettings {
                language: boot_info.language(),
                ..SystemSettings::default()
            }
        };

        // 15. Assemble unified HardwareInventory.
        let mem_stats = kernel_mm::memory_stats();
        let hypervisor_name = platform
            .hypervisor
            .as_str()
            .map(String::from)
            .or_else(|| cpu_report.hypervisor.map(|h| format!("{h:?}")));
        let hw = HardwareInventory {
            firmware: Some(boot_info.firmware),
            boot_mode: Some(boot_info.boot_mode),
            motherboard_chipset: platform.motherboard_chipset.clone(),
            hypervisor: hypervisor_name,
            cpu: cpu_info,
            memory_stats: mem_stats,
            dimms,
            gpus: gpu.devices_cloned(),
            storage_devices: storage_infos,
            net_devices: net_devices_info,
            audio_devices: audio_infos,
            pci_devices: pci_summaries,
        };

        // 16. Emit structured COM1 boot & hardware diagnostics.
        Self::log_boot_diagnostics(
            &boot_info,
            &hw,
            &os_version,
            width,
            height,
            online_cores,
            mounted.cdrom_mounted,
            root_is_astralisfs,
            boot_esp_mounted,
        );

        // 17. Construct Aero Desktop Shell & optional Aero Installer Wizard.
        let mut desktop = Box::new(AeroDesktop::new(width, height, settings.theme));
        desktop.set_blur(settings.blur_radius as u32);
        desktop.set_opacity(settings.glass_opacity);

        let (screen_mode, installer) = match boot_info.boot_mode {
            BootMode::InstalledDisk => (ScreenMode::Desktop, None),
            BootMode::LiveInstaller | BootMode::Recovery => {
                let mut wiz = Box::new(
                    AeroInstaller::new(width, height, boot_info.firmware, installable_disks)
                        .with_language(settings.language),
                );
                wiz.set_theme(settings.theme);
                (ScreenMode::Installer, Some(wiz))
            }
        };

        let (net_connected, net_ip) = match net_stack.as_ref().and_then(|n| n.config()) {
            Some(cfg) => (true, cfg.ip),
            None => (false, [0, 0, 0, 0]),
        };

        let status = DesktopStatusInfo {
            username: settings.username.clone(),
            hostname: settings.hostname.clone(),
            language: settings.language,
            ime_hangul: settings.language == Language::Korean,
            net_connected,
            net_ip,
            update_available: None,
            firmware: boot_info.firmware,
            active_slot: boot_info.active_slot,
            time: platform.read_system_time(),
            is_live_mode: boot_info.boot_mode != BootMode::InstalledDisk,
        };

        let backbuffer = vec![0xFF0A_1828u32; (width as usize).saturating_mul(height as usize)];

        let mut rt = Box::new(Self {
            boot_info,
            initrd_bytes,
            font,
            platform,
            gpu,
            storage,
            installed_disk,
            boot_esp_mounted,
            root_is_astralisfs,
            vfs,
            net: net_stack,
            audio,
            hw,
            boot_cfg,
            os_version,
            settings,
            update_status: UpdateStatus::Idle,
            screen_mode,
            installer,
            last_installed_disk_idx: None,
            desktop,
            apps: BTreeMap::new(),
            status,
            width,
            height,
            available_resolutions,
            backbuffer,
            serial_cmd: SerialCommandReader::new(),
            tick: 0,
            dirty: true,
        });

        // 18. Render and present initial frame BEFORE emitting UI_READY!
        rt.render_and_present();

        let screen_label = rt.current_screen_label();
        serial_println!("[ASTRALIS] UI_READY screen={}", screen_label);
        let _ = klog_info!("ui", "Aero UI ready on screen={}", screen_label);

        // 19. Enable hardware interrupts for LAPIC timer + PS/2 IRQ1/IRQ12.
        cpu::sti();

        rt
    }

    fn firmware_tag(fw: astralis_abi::BootFirmware) -> &'static str {
        match fw {
            astralis_abi::BootFirmware::Uefi => "UEFI",
            astralis_abi::BootFirmware::LegacyBios => "BIOS",
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn log_boot_diagnostics(
        boot_info: &BootInfo,
        hw: &HardwareInventory,
        os_version: &str,
        width: u32,
        height: u32,
        online_cores: usize,
        cdrom_mounted: bool,
        root_is_astralisfs: bool,
        boot_esp_mounted: bool,
    ) {
        serial_println!(
            "[ASTRALIS] BOOT_OK mode={} firmware={} slot={} fallback={} version={} res={}x{}",
            boot_info.boot_mode.as_str(),
            Self::firmware_tag(boot_info.firmware),
            slot_name(boot_info.active_slot),
            boot_info.fallback_triggered,
            os_version,
            width,
            height,
        );
        serial_println!(
            "[ASTRALIS] HW_CPU vendor=\"{}\" brand=\"{}\" cores={}P/{}L online={} tsc_mhz={}",
            hw.cpu.vendor,
            hw.cpu.brand,
            hw.cpu.physical_cores,
            hw.cpu.logical_cores,
            online_cores,
            hw.cpu.tsc_freq_mhz,
        );
        serial_println!(
            "[ASTRALIS] HW_MEM total_mib={} usable_mib={} heap_mib={} dimms={}",
            hw.memory_stats.total_bytes / (1024 * 1024),
            hw.memory_stats.usable_bytes / (1024 * 1024),
            hw.memory_stats.kernel_heap_total / (1024 * 1024),
            hw.dimms.len(),
        );
        if let Some(gpu0) = hw.gpus.first() {
            serial_println!(
                "[ASTRALIS] HW_GPU count={} active=\"{}\" driver={} wc={} mode={}x{}",
                hw.gpus.len(),
                gpu0.model_name,
                gpu0.driver_name,
                gpu0.pat_wc_enabled,
                gpu0.current_mode.width,
                gpu0.current_mode.height,
            );
        } else {
            serial_println!("[ASTRALIS] HW_GPU count=0 active=\"headless\"");
        }
        let disk_summary: Vec<String> = hw
            .storage_devices
            .iter()
            .map(|d| format!("{}({:?},{}MiB)", d.name, d.bus, d.capacity_mib()))
            .collect();
        serial_println!(
            "[ASTRALIS] HW_STORAGE count={} cdrom={} root_afs={} esp={} devices=[{}]",
            hw.storage_devices.len(),
            cdrom_mounted,
            root_is_astralisfs,
            boot_esp_mounted,
            disk_summary.join(", "),
        );
        if let Some(nic0) = hw.net_devices.first() {
            let ip_str = nic0
                .ipv4_addr
                .map(|ip| format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]))
                .unwrap_or_else(|| String::from("none"));
            serial_println!(
                "[ASTRALIS] HW_NET count={} driver={} link={} ip={}",
                hw.net_devices.len(),
                nic0.driver_name,
                nic0.link_up,
                ip_str,
            );
        } else {
            serial_println!("[ASTRALIS] HW_NET count=0");
        }
    }

    fn current_screen_label(&self) -> &'static str {
        match self.screen_mode {
            ScreenMode::Installer => "Installer",
            ScreenMode::Desktop => {
                if self.desktop.is_logged_in() {
                    "Desktop"
                } else {
                    "Login"
                }
            }
        }
    }

    /// Runs the infinite main kernel event, input, automation, audio, network, and UI render loop.
    pub fn run_forever(&mut self) -> ! {
        let mut last_sched_ms = apic::uptime_ms();
        let mut last_ui_tick_ms = last_sched_ms;
        let mut last_rtc_ms = last_sched_ms;
        let mut input_events: Vec<InputEvent> = Vec::with_capacity(64);

        loop {
            let now_ms = apic::uptime_ms();

            // 1. Poll non-blocking audio streaming (HDA DMA ring / PC Speaker notes).
            let _ = self.audio.poll_playback(now_ms);

            // 2. Poll non-blocking network RX frames (ARP/ICMP responder).
            if let Some(ref mut net) = self.net {
                for _ in 0..8 {
                    match net.poll() {
                        Ok(true) => {}
                        _ => break,
                    }
                }
            }

            // 3. Poll non-blocking COM1 serial automation commands.
            let mut handled_activity = false;
            while let Some(cmd) = self.serial_cmd.poll_command() {
                handled_activity = true;
                self.handle_serial_command(cmd);
            }

            // 4. Drain lock-free PS/2 IRQ bytes + poll PS/2 / VMware vmmouse / USB HID safely.
            input_events.clear();
            let use_vmmouse = self.platform.vmmouse.is_active();
            while let Some((is_aux, byte)) = interrupts::pop_ps2_irq_byte() {
                if is_aux {
                    if !use_vmmouse {
                        self.platform.ps2.on_mouse_irq(byte, &mut input_events);
                    }
                } else if let Some(ev) = self.platform.ps2.on_keyboard_irq(byte) {
                    input_events.push(ev);
                }
            }
            cpu::without_interrupts(|| {
                self.platform.poll_input(&mut input_events);
            });

            if !input_events.is_empty() {
                handled_activity = true;
                for ev in input_events.drain(..) {
                    self.dispatch_input_event(ev);
                }
            }

            // 5. Drive scheduler accounting ticks every 10 ms.
            if now_ms.saturating_sub(last_sched_ms) >= 10 {
                last_sched_ms = now_ms;
                let _ = kernel_sched::on_timer_tick(0, now_ms);
            }

            // 6. Refresh RTC wall clock & memory stats once per second.
            if now_ms.saturating_sub(last_rtc_ms) >= 1_000 {
                last_rtc_ms = now_ms;
                self.status.time = self.platform.read_system_time();
                self.hw.memory_stats = kernel_mm::memory_stats();
                if let Some(ref net) = self.net {
                    let info = net.info();
                    if let Some(first) = self.hw.net_devices.first_mut() {
                        *first = info;
                    }
                }
                if self.screen_mode == ScreenMode::Desktop {
                    self.dirty = true;
                }
            }

            // 7. Periodic UI animation tick (~33 ms / 30 Hz).
            if now_ms.saturating_sub(last_ui_tick_ms) >= 33 {
                last_ui_tick_ms = now_ms;
                self.tick = self.tick.wrapping_add(1);
                let tick_ev = InputEvent::Tick { uptime_ms: now_ms };
                if self.screen_mode == ScreenMode::Installer {
                    if let Some(ref mut wiz) = self.installer {
                        let was_splash = matches!(wiz.step(), InstallerStep::Splash);
                        let _ = wiz.handle_input(tick_ev);
                        if was_splash || matches!(wiz.step(), InstallerStep::Installing) {
                            self.dirty = true;
                        }
                    }
                } else {
                    // Caret blink / live Task Manager refresh every ~15 UI ticks (~0.5s).
                    if self.tick % 15 == 0 {
                        self.dirty = true;
                    }
                }
            }

            // 8. Render & present whenever damaged.
            if self.dirty {
                self.render_and_present();
                self.dirty = false;
            } else if !handled_activity {
                // Sleep cleanly until next 10 ms LAPIC timer tick or keyboard/mouse IRQ.
                if interrupts::is_timer_irq_active() {
                    cpu::hlt();
                } else {
                    cpu::pause();
                }
            }
        }
    }

    // ========================================================================
    // Rendering & Display Presentation
    // ========================================================================

    fn render_and_present(&mut self) {
        let w = self.width;
        let h = self.height;
        let needed = (w as usize).saturating_mul(h as usize);
        if self.backbuffer.len() != needed {
            self.backbuffer.resize(needed, 0xFF0A_1828);
        }

        match self.screen_mode {
            ScreenMode::Installer => {
                if let Some(ref mut wiz) = self.installer {
                    wiz.render(&mut self.backbuffer, w, h, &self.font);
                }
            }
            ScreenMode::Desktop => {
                self.hw.memory_stats = kernel_mm::memory_stats();
                let tasks = kernel_sched::list_tasks();
                let cpu_history = kernel_sched::total_usage_history();
                let dmesg: Vec<String> = kernel_sched::read_dmesg()
                    .into_iter()
                    .map(|e| e.format_dmesg_line())
                    .collect();

                let mut app_ctx = AppContext {
                    vfs: &mut self.vfs,
                    hw: &self.hw,
                    tasks: &tasks,
                    cpu_history: &cpu_history,
                    dmesg: &dmesg,
                    language: self.settings.language,
                    theme: self.settings.theme,
                    blur_radius: self.settings.blur_radius,
                    glass_opacity: self.settings.glass_opacity,
                    resolution: (w, h),
                    available_resolutions: &self.available_resolutions,
                    time: self.status.time,
                    update_status: &self.update_status,
                    active_slot: self.boot_info.active_slot,
                    firmware: self.boot_info.firmware,
                    os_version: &self.os_version,
                    tick: self.tick,
                };

                let apps = &mut self.apps;
                let font = &self.font;
                let status = &self.status;
                let tick = self.tick;
                self.desktop.render(
                    &mut self.backbuffer,
                    w,
                    h,
                    font,
                    status,
                    tick,
                    |win_id, _app_id, canvas, client_rect, focused| {
                        if let Some(app_inst) = apps.get_mut(&win_id) {
                            app_inst.render(canvas, client_rect, font, &mut app_ctx, focused);
                        }
                    },
                );
            }
        }

        if self.gpu.has_display() {
            let _ = self.gpu.present_full(&self.backbuffer, w as usize);
        }
    }

    // ========================================================================
    // Input Routing (Installer & Desktop/Apps)
    // ========================================================================

    fn dispatch_input_event(&mut self, event: InputEvent) {
        self.dirty = true;
        match self.screen_mode {
            ScreenMode::Installer => {
                let action = if let Some(ref mut wiz) = self.installer {
                    wiz.handle_input(event)
                } else {
                    InstallerAction::None
                };
                self.handle_installer_action(action);
            }
            ScreenMode::Desktop => {
                let events = self.desktop.handle_input(event, &self.status, self.tick);
                for ev in events {
                    self.handle_desktop_event(ev);
                }
            }
        }
    }

    fn handle_installer_action(&mut self, action: InstallerAction) {
        match action {
            InstallerAction::None => {}
            InstallerAction::EnterLiveDesktop => {
                self.enter_live_desktop();
            }
            InstallerAction::BeginDiskInstall { disk_index, config } => {
                self.run_disk_install(disk_index, config, false);
            }
            InstallerAction::SaveOobeConfig(cfg) => {
                self.save_oobe_config(cfg);
            }
            InstallerAction::Reboot => self.do_reboot(),
            InstallerAction::Shutdown => self.do_shutdown(),
        }
    }

    fn enter_live_desktop(&mut self) {
        if let Some(ref wiz) = self.installer {
            self.settings.language = wiz.language();
            self.settings.theme = wiz.theme();
            self.status.language = self.settings.language;
            self.status.ime_hangul = self.settings.language == Language::Korean;
            self.desktop.set_theme(self.settings.theme);
        }
        self.screen_mode = ScreenMode::Desktop;
        self.desktop.bypass_login();
        self.render_and_present();
        self.dirty = false;
        serial_println!("[ASTRALIS] UI_READY screen=Desktop");
    }

    /// Resolves `KERNEL.ELF` bytes for installation via `/cdrom` -> `/boot` -> embedded signed `.aupd`.
    fn resolve_kernel_elf_for_install(&mut self) -> Option<Vec<u8>> {
        for path in [
            "/cdrom/ASTRALIS/KERNEL.ELF",
            "/cdrom/astralis/kernel.elf",
            "/boot/ASTRALIS/SLOT_A/KERNEL.ELF",
            "/boot/ASTRALIS/SLOT_B/KERNEL.ELF",
            "/boot/ASTRALIS/KERNEL.ELF",
        ] {
            if let Ok(bytes) = self.vfs.read_file(path) {
                if bytes.len() >= 64 && &bytes[0..4] == b"\x7FELF" {
                    return Some(bytes);
                }
            }
        }

        // Guaranteed fallback: extract verified KERNEL.ELF from embedded signed v1.0.1 `.aupd` in INITRD!
        if let Some(aupd) = extract_initrd_file(self.initrd_bytes, "payload/update_v1.0.1.aupd") {
            if let Ok(pkg) = AupdPackage::parse_and_verify(aupd, &ASTRALIS_UPDATE_PUBKEY) {
                if pkg.kernel.len() >= 64 && &pkg.kernel[0..4] == b"\x7FELF" {
                    return Some(pkg.kernel.to_vec());
                }
            }
        }

        None
    }

    /// Looks up the `StorageManager` index for installer target `disk_index`.
    fn resolve_storage_index_for_installer_disk(&self, disk_index: usize) -> Option<(usize, StorageDeviceInfo)> {
        let target_info = if let Some(ref wiz) = self.installer {
            wiz.disks().get(disk_index).cloned()
        } else {
            self.storage.lock().installable_disks().get(disk_index).cloned()
        }?;

        let mgr = self.storage.lock();
        let all = mgr.list_devices();
        let real_idx = all.iter().position(|d| d.id == target_info.id)?;
        Some((real_idx, target_info))
    }

    /// Executes real dual-boot disk installation (and optional immediate OOBE completion for `AUTO_INSTALL`).
    fn run_disk_install(&mut self, disk_index: usize, config: InstallConfig, auto_complete: bool) {
        let lang = config.language;
        let Some((real_idx, disk_info)) = self.resolve_storage_index_for_installer_disk(disk_index)
        else {
            let msg = format!("Target disk index {} not found", disk_index);
            serial_println!("[ASTRALIS] INSTALL_FAILED reason=\"{}\"", msg);
            if let Some(ref mut wiz) = self.installer {
                wiz.on_install_finished(Err(msg));
            }
            self.render_and_present();
            return;
        };

        let Some(kernel_elf) = self.resolve_kernel_elf_for_install() else {
            let msg = String::from("Unable to locate KERNEL.ELF on /cdrom, /boot, or INITRD");
            serial_println!("[ASTRALIS] INSTALL_FAILED reason=\"{}\"", msg);
            if let Some(ref mut wiz) = self.installer {
                wiz.on_install_finished(Err(msg));
            }
            self.render_and_present();
            return;
        };

        let payload = match InstallPayload::from_initrd_and_kernel(&kernel_elf, self.initrd_bytes) {
            Ok(p) => p,
            Err(e) => {
                let msg = e.localized_message(lang);
                serial_println!("[ASTRALIS] INSTALL_FAILED reason=\"{}\"", msg);
                if let Some(ref mut wiz) = self.installer {
                    wiz.on_install_finished(Err(msg));
                }
                self.render_and_present();
                return;
            }
        };

        if let Some(ref mut wiz) = self.installer {
            wiz.set_step(InstallerStep::Installing);
        }
        self.render_and_present();

        let mut raw_disk = ManagedBlockDevice::new(Arc::clone(&self.storage), real_idx);
        let w = self.width;
        let h = self.height;
        let font = &self.font;
        let backbuffer = &mut self.backbuffer;
        let gpu = &mut self.gpu;
        let installer = &mut self.installer;

        let result = install_to_disk(&mut raw_disk, &payload, &config, &mut |progress| {
            if let Some(ref mut wiz) = installer {
                wiz.update_install_progress(progress);
                wiz.render(backbuffer, w, h, font);
                if gpu.has_display() {
                    let _ = gpu.present_full(backbuffer, w as usize);
                }
            }
        });

        match result {
            Ok(report) => {
                self.last_installed_disk_idx = Some(real_idx);
                if auto_complete {
                    let _ = write_oobe_config_to_disk(&mut raw_disk, &config);
                }
                if let Some(ref mut wiz) = self.installer {
                    wiz.on_install_finished(Ok(report.clone()));
                    if auto_complete {
                        wiz.set_step(InstallerStep::Complete);
                    }
                }
                self.render_and_present();
                self.dirty = false;
                serial_println!(
                    "[ASTRALIS] INSTALL_COMPLETE disk={} kernel_lba={} initrd_lba={} gpt_ok={} bios_ok={}",
                    disk_info.name,
                    report.kernel_disk_lba,
                    report.initrd_disk_lba,
                    report.gpt_verified,
                    report.bios_header_verified,
                );
                let _ = klog_info!(
                    "installer",
                    "Installed Astralis OS to {} (kernel_lba={}, initrd_lba={})",
                    disk_info.name,
                    report.kernel_disk_lba,
                    report.initrd_disk_lba
                );
            }
            Err(e) => {
                let msg = e.localized_message(lang);
                serial_println!("[ASTRALIS] INSTALL_FAILED disk={} reason=\"{}\"", disk_info.name, msg);
                if let Some(ref mut wiz) = self.installer {
                    wiz.on_install_finished(Err(msg));
                }
                self.render_and_present();
                self.dirty = false;
            }
        }
    }

    fn save_oobe_config(&mut self, cfg: InstallConfig) {
        let Some(real_idx) = self.last_installed_disk_idx else {
            return;
        };
        let mut raw_disk = ManagedBlockDevice::new(Arc::clone(&self.storage), real_idx);
        match write_oobe_config_to_disk(&mut raw_disk, &cfg) {
            Ok(()) => {
                serial_println!(
                    "[ASTRALIS] OOBE_SAVED user={} host={} lang={} theme={}",
                    cfg.sanitized_username(),
                    cfg.sanitized_hostname(),
                    cfg.language.code(),
                    theme_config_key(cfg.theme),
                );
            }
            Err(e) => {
                let _ = klog_warn!("installer", "Failed saving OOBE config: {}", e);
            }
        }
    }

    // ========================================================================
    // Desktop Shell & Built-In App Dispatch
    // ========================================================================

    fn open_or_launch_app(&mut self, app_id: DesktopAppId) -> WindowId {
        let kind = desktop_to_app_kind(app_id);
        let inst = AppInstance::new(kind);
        let (w, h) = app_id.default_window_size();
        let title = inst.title(self.settings.language);
        let win_id = self.desktop.open_window(app_id, title, w, h);
        self.apps.insert(win_id, inst);
        self.dirty = true;
        win_id
    }

    fn handle_desktop_event(&mut self, event: DesktopEvent) {
        match event {
            DesktopEvent::None => {}
            DesktopEvent::LaunchApp(app_id) | DesktopEvent::OpenDesktopContextAction(app_id) => {
                let _ = self.open_or_launch_app(app_id);
            }
            DesktopEvent::WindowFocused(_id) => {
                self.dirty = true;
            }
            DesktopEvent::WindowClosed(id) => {
                self.apps.remove(&id);
                self.dirty = true;
            }
            DesktopEvent::ForwardToApp {
                win_id,
                app: _,
                event,
                client_rect,
            } => {
                let action = {
                    let tasks = kernel_sched::list_tasks();
                    let cpu_history = kernel_sched::total_usage_history();
                    let dmesg: Vec<String> = kernel_sched::read_dmesg()
                        .into_iter()
                        .map(|e| e.format_dmesg_line())
                        .collect();

                    let mut app_ctx = AppContext {
                        vfs: &mut self.vfs,
                        hw: &self.hw,
                        tasks: &tasks,
                        cpu_history: &cpu_history,
                        dmesg: &dmesg,
                        language: self.settings.language,
                        theme: self.settings.theme,
                        blur_radius: self.settings.blur_radius,
                        glass_opacity: self.settings.glass_opacity,
                        resolution: (self.width, self.height),
                        available_resolutions: &self.available_resolutions,
                        time: self.status.time,
                        update_status: &self.update_status,
                        active_slot: self.boot_info.active_slot,
                        firmware: self.boot_info.firmware,
                        os_version: &self.os_version,
                        tick: self.tick,
                    };

                    if let Some(app_inst) = self.apps.get_mut(&win_id) {
                        app_inst.handle_input(event, client_rect, &mut app_ctx)
                    } else {
                        AppAction::None
                    }
                };
                self.handle_app_action(Some(win_id), action);
            }
            DesktopEvent::ToggleLanguage => {
                let next = self.settings.language.toggle();
                self.apply_language(next);
            }
            DesktopEvent::ToggleIme => {
                self.status.ime_hangul = !self.status.ime_hangul;
                self.dirty = true;
            }
            DesktopEvent::ChangeTheme(theme) => {
                self.apply_theme(theme);
            }
            DesktopEvent::LoggedIn => {
                self.dirty = true;
                serial_println!("[ASTRALIS] UI_READY screen=Desktop");
            }
            DesktopEvent::Reboot => self.do_reboot(),
            DesktopEvent::Shutdown => self.do_shutdown(),
        }
    }

    fn handle_app_action(&mut self, source_win: Option<WindowId>, action: AppAction) {
        match action {
            AppAction::None => {}
            AppAction::OpenApp(kind) => {
                let _ = self.open_or_launch_app(app_kind_to_desktop(kind));
            }
            AppAction::OpenFileInNotepad(path) => {
                let inst = AppInstance::open_notepad_file(&path, &mut self.vfs);
                let title = inst.title(self.settings.language);
                let (w, h) = DesktopAppId::Notepad.default_window_size();
                let win_id = self.desktop.open_window(DesktopAppId::Notepad, title, w, h);
                self.apps.insert(win_id, inst);
                self.dirty = true;
            }
            AppAction::SetLanguage(lang) => {
                self.apply_language(lang);
            }
            AppAction::SetTheme(theme) => {
                self.apply_theme(theme);
            }
            AppAction::SetBlur(blur) => {
                self.settings.blur_radius = blur.min(14);
                self.desktop.set_blur(self.settings.blur_radius as u32);
                if self.root_is_astralisfs {
                    save_theme_settings(
                        &mut self.vfs,
                        self.settings.theme,
                        self.settings.blur_radius,
                        self.settings.glass_opacity,
                    );
                }
                self.dirty = true;
            }
            AppAction::SetOpacity(opacity) => {
                self.settings.glass_opacity = opacity.clamp(80, 240);
                self.desktop.set_opacity(self.settings.glass_opacity);
                if self.root_is_astralisfs {
                    save_theme_settings(
                        &mut self.vfs,
                        self.settings.theme,
                        self.settings.blur_radius,
                        self.settings.glass_opacity,
                    );
                }
                self.dirty = true;
            }
            AppAction::SetResolution(new_w, new_h) => {
                self.apply_resolution(new_w, new_h);
            }
            AppAction::KillTask(pid) => {
                let _ = kernel_sched::kill_task(ProcessId(pid));
                self.dirty = true;
            }
            AppAction::CheckForUpdates => {
                self.check_for_updates();
            }
            AppAction::ApplyUpdate { offline_path } => {
                let _ = self.apply_update(offline_path.as_deref());
            }
            AppAction::PingHost(ip) => {
                let msg = self.execute_ping(ip);
                if let Some(wid) = source_win {
                    if let Some(term) = self.apps.get_mut(&wid).and_then(|a| a.as_terminal_mut()) {
                        term.push_output(&msg);
                    }
                }
                self.dirty = true;
            }
            AppAction::Reboot => self.do_reboot(),
            AppAction::Shutdown => self.do_shutdown(),
        }
    }

    fn apply_language(&mut self, lang: Language) {
        self.settings.language = lang;
        self.status.language = lang;
        self.status.ime_hangul = lang == Language::Korean;
        if let Some(ref mut wiz) = self.installer {
            wiz.set_language(lang);
        }
        if self.root_is_astralisfs {
            save_user_language(
                &mut self.vfs,
                &self.settings,
                &mut self.boot_cfg,
                self.boot_esp_mounted,
            );
        }
        self.dirty = true;
    }

    fn apply_theme(&mut self, theme: AeroThemeColor) {
        self.settings.theme = theme;
        self.desktop.set_theme(theme);
        if let Some(ref mut wiz) = self.installer {
            wiz.set_theme(theme);
        }
        if self.root_is_astralisfs {
            save_theme_settings(
                &mut self.vfs,
                self.settings.theme,
                self.settings.blur_radius,
                self.settings.glass_opacity,
            );
        }
        self.dirty = true;
    }

    fn apply_resolution(&mut self, new_w: u32, new_h: u32) {
        if let Ok(mode) = self.gpu.set_mode(new_w, new_h) {
            self.width = mode.width;
            self.height = mode.height;
            self.backbuffer =
                vec![0xFF0A_1828u32; (self.width as usize).saturating_mul(self.height as usize)];
            self.platform.set_screen_size(self.width, self.height);
            self.desktop.resize(self.width, self.height);
            if let Some(ref mut wiz) = self.installer {
                wiz.resize(self.width, self.height);
            }
            self.hw.gpus = self.gpu.devices_cloned();
            self.dirty = true;
            serial_println!("[ASTRALIS] RES_SET {}x{}", self.width, self.height);
        }
    }

    fn execute_ping(&mut self, ip: [u8; 4]) -> String {
        let Some(ref mut net) = self.net else {
            return format!(
                "ping: no network interface available (target {}.{}.{}.{})",
                ip[0], ip[1], ip[2], ip[3]
            );
        };
        if net.config().is_none() && net.device().link_up() {
            let _ = net.configure_dhcp(1_000);
        }
        match net.ping(ip, 1_500) {
            Ok(rtt_ms) => format!(
                "64 bytes from {}.{}.{}.{}: icmp_seq=1 ttl=64 time={} ms",
                ip[0], ip[1], ip[2], ip[3], rtt_ms
            ),
            Err(e) => format!(
                "ping {}.{}.{}.{} failed: {:?}",
                ip[0], ip[1], ip[2], ip[3], e
            ),
        }
    }

    // ========================================================================
    // Signed A/B Auto-Update (HTTP Manifest + Local `.aupd` + Contiguous ESP + LBA 34 ASTB)
    // ========================================================================

    fn load_local_aupd(&mut self, preferred_path: Option<&str>) -> Option<Vec<u8>> {
        if let Some(path) = preferred_path {
            if let Ok(bytes) = self.vfs.read_file(path) {
                if !bytes.is_empty() {
                    return Some(bytes);
                }
            }
        }
        for candidate in [
            DEFAULT_OFFLINE_AUPD_PATH,
            "/cdrom/ASTRALIS/UPDATES/astralis-1.0.1.aupd",
            "/cdrom/ASTRALIS/UPDATES/ASTRALIS_1_0_1.AUPD",
        ] {
            if let Ok(bytes) = self.vfs.read_file(candidate) {
                if !bytes.is_empty() {
                    return Some(bytes);
                }
            }
        }
        extract_initrd_file(self.initrd_bytes, "payload/update_v1.0.1.aupd").map(|s| s.to_vec())
    }

    fn check_for_updates(&mut self) {
        self.update_status = UpdateStatus::Checking;
        self.render_and_present();

        // 1. Try online HTTP manifest check (`http://10.0.2.2:8080/manifest.json`) if networked.
        let url = self.settings.update_url.clone();
        if let Some(ref mut net) = self.net {
            if net.config().is_some() {
                if let Ok(parsed_url) = drivers_net::parse_http_url(&url) {
                    if let Ok(resp) =
                        net.http_get_with_timeout(&parsed_url.host, parsed_url.port, &parsed_url.path, 2_500)
                    {
                        if resp.status_code == 200 {
                            match parse_manifest_and_check(
                                &self.os_version,
                                &resp.body,
                                &ASTRALIS_UPDATE_PUBKEY,
                            ) {
                                Ok(Some(manifest)) => {
                                    self.status.update_available = Some(manifest.version.clone());
                                    self.update_status = UpdateStatus::Available(manifest);
                                    self.dirty = true;
                                    return;
                                }
                                Ok(None) => {
                                    self.status.update_available = None;
                                    self.update_status = UpdateStatus::UpToDate {
                                        current_version: self.os_version.clone(),
                                    };
                                    self.dirty = true;
                                    return;
                                }
                                Err(_) => {}
                            }
                        }
                    }
                }
            }
        }

        // 2. Fallback to signed local `.aupd` package check (`/updates/astralis-1.0.1.aupd` / initrd).
        if let Some(bytes) = self.load_local_aupd(None) {
            match AupdPackage::parse_and_verify(&bytes, &ASTRALIS_UPDATE_PUBKEY) {
                Ok(pkg) => {
                    let newer = is_newer_version(&self.os_version, &pkg.manifest.version)
                        .unwrap_or(false);
                    if newer {
                        self.status.update_available = Some(pkg.manifest.version.clone());
                        self.update_status = UpdateStatus::Available(pkg.manifest);
                    } else {
                        self.status.update_available = None;
                        self.update_status = UpdateStatus::UpToDate {
                            current_version: self.os_version.clone(),
                        };
                    }
                }
                Err(e) => {
                    self.update_status = UpdateStatus::Failed(format!("{e}"));
                }
            }
        } else {
            self.update_status = UpdateStatus::UpToDate {
                current_version: self.os_version.clone(),
            };
        }
        self.dirty = true;
    }

    /// Ensures `/boot` ESP is mounted on demand if an installed disk exists (e.g. after `AUTO_INSTALL`).
    fn ensure_boot_esp_for_update(&mut self) -> Option<InstalledDiskInfo> {
        if let Some(info) = self.installed_disk {
            if self.boot_esp_mounted {
                return Some(info);
            }
        }
        let devices = self.storage.lock().list_devices();
        let info = find_installed_astralis_disk(&self.storage, &devices)?;
        let esp_handle = ManagedBlockDevice::new(Arc::clone(&self.storage), info.disk_index);
        let esp_part =
            PartitionBlockDevice::new(esp_handle, info.esp_start_lba, info.esp_sectors).ok()?;
        let fat = Fat32Fs::mount(esp_part).ok()?;
        let _ = self.vfs.mount_or_replace(MOUNT_BOOT, Box::new(fat)).ok()?;
        self.installed_disk = Some(info);
        self.boot_esp_mounted = true;

        if let Ok(bytes) = self.vfs.read_file("/boot/ASTRALIS/BOOT.CFG") {
            if let Ok(text) = core::str::from_utf8(&bytes) {
                if let Ok(parsed) = BootSlotConfig::parse(text) {
                    self.boot_cfg = parsed;
                }
            }
        }
        Some(info)
    }

    fn fail_update(&mut self, msg: String) -> Result<(u8, String), String> {
        self.update_status = UpdateStatus::Failed(msg.clone());
        self.dirty = true;
        serial_println!("[ASTRALIS] UPDATE_FAILED reason=\"{}\"", msg);
        let _ = klog_warn!("updater", "Update failed: {}", msg);
        Err(msg)
    }

    fn apply_update(&mut self, offline_path: Option<&str>) -> Result<(u8, String), String> {
        // Capture any previously discovered HTTP package URL BEFORE overwriting `update_status`.
        let remote_url = if offline_path.is_none() {
            match &self.update_status {
                UpdateStatus::Available(m) if m.package_url.starts_with("http://") => {
                    Some(m.package_url.clone())
                }
                _ => None,
            }
        } else {
            None
        };

        // 1. Obtain `.aupd` bytes (explicit local path -> HTTP download if Available -> local fallback).
        let mut aupd_bytes: Option<Vec<u8>> = None;
        if offline_path.is_some() {
            self.update_status = UpdateStatus::Verifying;
            self.render_and_present();
            aupd_bytes = self.load_local_aupd(offline_path);
        } else {
            if let Some(pkg_url) = remote_url {
                self.update_status = UpdateStatus::Downloading {
                    progress_percent: 25,
                };
                self.render_and_present();
                if let Some(ref mut net) = self.net {
                    if net.config().is_some() {
                        if let Ok(parsed) = drivers_net::parse_http_url(&pkg_url) {
                            if let Ok(resp) = net.http_get_with_timeout(
                                &parsed.host,
                                parsed.port,
                                &parsed.path,
                                8_000,
                            ) {
                                if resp.status_code == 200 && !resp.body.is_empty() {
                                    aupd_bytes = Some(resp.body);
                                }
                            }
                        }
                    }
                }
            }
            self.update_status = UpdateStatus::Verifying;
            self.render_and_present();
            if aupd_bytes.is_none() {
                aupd_bytes = self.load_local_aupd(None);
            }
        }

        let Some(bytes) = aupd_bytes else {
            return self.fail_update(String::from("Update package (.aupd) not found"));
        };

        // 2. Cryptographic Ed25519 + SHA-256 verification before touching any disk sectors!
        let parsed_pkg = match AupdPackage::parse_and_verify(&bytes, &ASTRALIS_UPDATE_PUBKEY) {
            Ok(pkg) => pkg,
            Err(e) => {
                return self.fail_update(format!("Ed25519/SHA-256 verification failed: {e}"));
            }
        };
        let pkg_has_initrd = parsed_pkg.initrd.is_some();
        let target_slot = self.boot_cfg.inactive_slot();

        self.update_status = UpdateStatus::StagingToSlot {
            target_slot,
            progress_percent: 45,
        };
        self.render_and_present();

        // 3. Stage atomically to inactive A/B slot on `/boot` FAT32 ESP (`write_file_contiguous`)
        //    and patch LBA 34 Legacy BIOS `ASTB` header!
        let Some(disk_info) = self.ensure_boot_esp_for_update() else {
            return self.fail_update(String::from(
                "No installed Astralis ESP disk mounted for A/B update",
            ));
        };

        let applied = {
            let mut slot_storage = KernelBootSlotStorage::new(&mut self.vfs, &self.storage, disk_info);
            apply_verified_aupd(
                &mut slot_storage,
                &mut self.boot_cfg,
                &bytes,
                &ASTRALIS_UPDATE_PUBKEY,
            )
        };

        match applied {
            Ok(UpdateStatus::ReadyToReboot {
                target_slot: staged_slot,
                new_version,
            }) => {
                // If this `.aupd` is kernel-only (`initrd: None`), preserve current `INITRD.IMG`
                // contiguously in the target slot so Korean fonts stay active on reboot!
                if !pkg_has_initrd && !self.initrd_bytes.is_empty() {
                    let _ = preserve_initrd_in_slot(
                        &mut self.vfs,
                        &self.storage,
                        disk_info,
                        &self.boot_cfg,
                        staged_slot,
                        self.initrd_bytes,
                    );
                }

                self.update_status = UpdateStatus::ReadyToReboot {
                    target_slot: staged_slot,
                    new_version: new_version.clone(),
                };
                self.status.update_available = None;
                self.dirty = true;
                serial_println!(
                    "[ASTRALIS] UPDATE_APPLIED version={} target_slot={}",
                    new_version,
                    slot_name(staged_slot)
                );
                let _ = klog_info!(
                    "updater",
                    "Staged signed update v{} to SLOT_{} (pending, attempts={})",
                    new_version,
                    slot_name(staged_slot),
                    self.boot_cfg.boot_attempts
                );
                Ok((staged_slot, new_version))
            }
            Ok(other) => {
                self.update_status = other;
                self.dirty = true;
                Ok((target_slot, self.os_version.clone()))
            }
            Err(e) => self.fail_update(format!("{e}")),
        }
    }

    // ========================================================================
    // Structured COM1 Serial Automation Command Executor
    // ========================================================================

    fn handle_serial_command(&mut self, cmd: SerialCommand) {
        match cmd {
            SerialCommand::Ping => {
                serial_println!("[ASTRALIS] PONG");
            }
            SerialCommand::DumpState => {
                let open_apps: Vec<&str> = self
                    .desktop
                    .open_windows()
                    .iter()
                    .map(|(_, app)| app.slug())
                    .collect();
                let disk_names: Vec<String> = self
                    .hw
                    .storage_devices
                    .iter()
                    .map(|d| d.name.clone())
                    .collect();
                serial_println!(
                    "[ASTRALIS] STATE mode={} screen={} firmware={} slot={} fallback={} version={} res={}x{} lang={} theme={} windows=[{}] disks=[{}] net={}",
                    self.boot_info.boot_mode.as_str(),
                    self.current_screen_label(),
                    Self::firmware_tag(self.boot_info.firmware),
                    slot_name(self.boot_info.active_slot),
                    self.boot_info.fallback_triggered,
                    self.os_version,
                    self.width,
                    self.height,
                    self.settings.language.code(),
                    theme_config_key(self.settings.theme),
                    open_apps.join(","),
                    disk_names.join(","),
                    if self.status.net_connected {
                        self.status.format_ip()
                    } else {
                        String::from("none")
                    },
                );
            }
            SerialCommand::AutoInstall { disk_index } => {
                let cfg = self
                    .installer
                    .as_ref()
                    .map(|w| w.config().clone())
                    .unwrap_or_else(|| InstallConfig {
                        language: self.settings.language,
                        theme: self.settings.theme,
                        ..InstallConfig::default()
                    });
                self.run_disk_install(disk_index, cfg, true);
            }
            SerialCommand::EnterLive => {
                self.enter_live_desktop();
            }
            SerialCommand::Login => {
                self.screen_mode = ScreenMode::Desktop;
                if !self.desktop.is_logged_in() {
                    self.desktop.bypass_login();
                }
                self.render_and_present();
                self.dirty = false;
                serial_println!("[ASTRALIS] UI_READY screen=Desktop");
            }
            SerialCommand::OpenApp(name) => {
                if let Some(app_id) = parse_app_name(&name) {
                    if self.screen_mode != ScreenMode::Desktop {
                        self.enter_live_desktop();
                    } else if !self.desktop.is_logged_in() {
                        self.desktop.bypass_login();
                    }
                    let _ = self.open_or_launch_app(app_id);
                    self.render_and_present();
                    self.dirty = false;
                    serial_println!("[ASTRALIS] APP_OPENED {}", app_id.slug());
                } else {
                    serial_println!("[ASTRALIS] ERR unknown app '{}'", name);
                }
            }
            SerialCommand::StartMenu => {
                if self.screen_mode != ScreenMode::Desktop {
                    self.enter_live_desktop();
                } else if !self.desktop.is_logged_in() {
                    self.desktop.bypass_login();
                }
                self.desktop.toggle_start_menu();
                self.render_and_present();
                self.dirty = false;
                serial_println!(
                    "[ASTRALIS] START_MENU_TOGGLED open={}",
                    self.desktop.start_menu.is_open()
                );
            }
            SerialCommand::TermCmd(cmdline) => {
                if self.screen_mode != ScreenMode::Desktop {
                    self.enter_live_desktop();
                } else if !self.desktop.is_logged_in() {
                    self.desktop.bypass_login();
                }

                // Reuse existing open Terminal window or launch a fresh one.
                let term_win = self
                    .desktop
                    .windows_for_app(DesktopAppId::Terminal)
                    .last()
                    .copied()
                    .unwrap_or_else(|| self.open_or_launch_app(DesktopAppId::Terminal));
                self.desktop.focus_window(term_win);

                let before_lines = self
                    .apps
                    .get(&term_win)
                    .and_then(|inst| match inst {
                        AppInstance::Terminal(t) => Some(t.output_lines().len()),
                        _ => None,
                    })
                    .unwrap_or(0);

                let action = {
                    let tasks = kernel_sched::list_tasks();
                    let cpu_history = kernel_sched::total_usage_history();
                    let dmesg: Vec<String> = kernel_sched::read_dmesg()
                        .into_iter()
                        .map(|e| e.format_dmesg_line())
                        .collect();

                    let mut app_ctx = AppContext {
                        vfs: &mut self.vfs,
                        hw: &self.hw,
                        tasks: &tasks,
                        cpu_history: &cpu_history,
                        dmesg: &dmesg,
                        language: self.settings.language,
                        theme: self.settings.theme,
                        blur_radius: self.settings.blur_radius,
                        glass_opacity: self.settings.glass_opacity,
                        resolution: (self.width, self.height),
                        available_resolutions: &self.available_resolutions,
                        time: self.status.time,
                        update_status: &self.update_status,
                        active_slot: self.boot_info.active_slot,
                        firmware: self.boot_info.firmware,
                        os_version: &self.os_version,
                        tick: self.tick,
                    };

                    if let Some(term) = self.apps.get_mut(&term_win).and_then(|a| a.as_terminal_mut())
                    {
                        term.execute_line(&cmdline, &mut app_ctx)
                    } else {
                        AppAction::None
                    }
                };

                self.handle_app_action(Some(term_win), action);

                let new_output = self
                    .apps
                    .get(&term_win)
                    .and_then(|inst| match inst {
                        AppInstance::Terminal(t) => {
                            let all = t.output_lines();
                            let start = before_lines.min(all.len());
                            let joined: Vec<&str> = all[start..].to_vec();
                            Some(joined.join(" | "))
                        }
                        _ => None,
                    })
                    .unwrap_or_default();

                self.render_and_present();
                self.dirty = false;
                serial_println!("[ASTRALIS] TERM_OUT {}", new_output);
            }
            SerialCommand::ApplyUpdateLocal => {
                let _ = self.apply_update(Some(DEFAULT_OFFLINE_AUPD_PATH));
                self.render_and_present();
                self.dirty = false;
            }
            SerialCommand::SetLang(lang) => {
                self.apply_language(lang);
                self.render_and_present();
                self.dirty = false;
                serial_println!("[ASTRALIS] LANG_SET {}", lang.code());
            }
            SerialCommand::SetTheme(theme) => {
                self.apply_theme(theme);
                self.render_and_present();
                self.dirty = false;
                serial_println!("[ASTRALIS] THEME_SET {}", theme_config_key(theme));
            }
            SerialCommand::Reboot => self.do_reboot(),
            SerialCommand::Shutdown => self.do_shutdown(),
            SerialCommand::Unknown(raw) => {
                serial_println!("[ASTRALIS] ERR unknown_cmd=\"{}\"", raw);
            }
        }
    }

    // ========================================================================
    // Clean Power Control (Reboot & Shutdown)
    // ========================================================================

    fn do_reboot(&mut self) -> ! {
        let _ = self.vfs.sync();
        serial_println!("[ASTRALIS] REBOOTING");
        cpu::cli();
        unsafe {
            self.platform.reboot();
        }
        loop {
            cpu::hlt();
        }
    }

    fn do_shutdown(&mut self) -> ! {
        let _ = self.vfs.sync();
        serial_println!("[ASTRALIS] SHUTTING_DOWN");
        cpu::cli();
        unsafe {
            self.platform.shutdown();
        }
        loop {
            cpu::hlt();
        }
    }
}
