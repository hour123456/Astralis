//! Built-in Windows 7 Aero desktop applications for Astralis OS:
//! File Explorer, Astralis Shell Terminal, Task Manager, Device Manager,
//! Control Panel & A/B Auto-Updater, Notepad (Korean 2-Beolsik IME), and Calculator.
//!
//! Pure Rust `#![cfg_attr(not(test), no_std)]` + `alloc`, zero external crate dependencies.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod calculator;
pub mod control_panel;
pub mod devmgr;
pub mod explorer;
pub mod notepad;
pub mod taskmgr;
pub mod terminal;
pub mod util;

use alloc::string::{String, ToString};

use aero_wm::{tr, Canvas, Rect, TextKey};
use astralis_font::FontRenderer;
use astralis_fs::Vfs;
use kernel_sched::TaskInfo;

pub use astralis_abi::{
    AeroThemeColor, BootFirmware, HardwareInventory, InputEvent, KeyCode, Language, SystemAction,
    SystemTime, UpdateStatus,
};

pub use calculator::{CalcError, CalcKey, CalcOp, CalculatorApp};
pub use control_panel::{ControlPanelApp, ControlPanelTab, DEFAULT_OFFLINE_AUPD_PATH};
pub use devmgr::{DeviceCategory, DeviceManagerApp, DeviceNodeId};
pub use explorer::FileExplorerApp;
pub use notepad::NotepadApp;
pub use taskmgr::{TaskManagerApp, TaskManagerTab};
pub use terminal::TerminalApp;

/// Identifiers for all built-in Astralis OS desktop applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppKind {
    Explorer,
    Terminal,
    TaskManager,
    DeviceManager,
    ControlPanel,
    AutoUpdate,
    Notepad,
    Calculator,
}

impl AppKind {
    /// Complete list of all launchable built-in applications.
    pub const ALL: [Self; 8] = [
        Self::Explorer,
        Self::Terminal,
        Self::TaskManager,
        Self::DeviceManager,
        Self::ControlPanel,
        Self::AutoUpdate,
        Self::Notepad,
        Self::Calculator,
    ];

    /// Localized bilingual window title for this application.
    pub const fn title(self, lang: Language) -> &'static str {
        match self {
            Self::Explorer => tr(lang, TextKey::AppExplorerTitle),
            Self::Terminal => tr(lang, TextKey::AppTerminalTitle),
            Self::TaskManager => tr(lang, TextKey::AppTaskManagerTitle),
            Self::DeviceManager => tr(lang, TextKey::AppDeviceManagerTitle),
            Self::ControlPanel => tr(lang, TextKey::AppControlPanelTitle),
            Self::AutoUpdate => tr(lang, TextKey::DesktopUpdater),
            Self::Notepad => tr(lang, TextKey::AppNotepadTitle),
            Self::Calculator => tr(lang, TextKey::AppCalculatorTitle),
        }
    }

    /// Recommended initial `(width, height)` in pixels for this application's window.
    pub const fn default_size(self) -> (u32, u32) {
        match self {
            Self::Explorer => (740, 480),
            Self::Terminal => (720, 440),
            Self::TaskManager => (680, 480),
            Self::DeviceManager => (740, 480),
            Self::ControlPanel | Self::AutoUpdate => (740, 500),
            Self::Notepad => (640, 440),
            Self::Calculator => (320, 420),
        }
    }
}

/// Live OS context borrowed by every built-in application during `render` and `handle_input`.
pub struct AppContext<'a> {
    pub vfs: &'a mut Vfs,
    pub hw: &'a HardwareInventory,
    pub tasks: &'a [TaskInfo],
    pub cpu_history: &'a [u8],
    pub dmesg: &'a [String],
    pub language: Language,
    pub theme: AeroThemeColor,
    pub blur_radius: u8,
    pub glass_opacity: u8,
    pub resolution: (u32, u32),
    pub available_resolutions: &'a [(u32, u32)],
    pub time: SystemTime,
    pub update_status: &'a UpdateStatus,
    pub active_slot: u8,
    pub firmware: BootFirmware,
    pub os_version: &'a str,
    pub tick: u64,
}

/// Actions emitted by built-in applications back to the desktop/kernel orchestrator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppAction {
    #[default]
    None,
    OpenApp(AppKind),
    OpenFileInNotepad(String),
    SetLanguage(Language),
    SetTheme(AeroThemeColor),
    SetBlur(u8),
    SetOpacity(u8),
    SetResolution(u32, u32),
    KillTask(u64),
    CheckForUpdates,
    ApplyUpdate {
        offline_path: Option<String>,
    },
    PingHost([u8; 4]),
    Reboot,
    Shutdown,
}

/// Runtime instance enum wrapping all 7 built-in Aero applications.
///
/// Launching [`AppKind::AutoUpdate`] instantiates [`AppInstance::ControlPanel`]
/// pre-opened directly to [`ControlPanelTab::AutoUpdate`].
#[derive(Debug, Clone)]
pub enum AppInstance {
    Explorer(FileExplorerApp),
    Terminal(TerminalApp),
    TaskManager(TaskManagerApp),
    DeviceManager(DeviceManagerApp),
    ControlPanel(ControlPanelApp),
    Notepad(NotepadApp),
    Calculator(CalculatorApp),
}

impl AppInstance {
    /// Creates a new application instance for `kind`.
    pub fn new(kind: AppKind) -> Self {
        match kind {
            AppKind::Explorer => Self::Explorer(FileExplorerApp::new()),
            AppKind::Terminal => Self::Terminal(TerminalApp::new()),
            AppKind::TaskManager => Self::TaskManager(TaskManagerApp::new()),
            AppKind::DeviceManager => Self::DeviceManager(DeviceManagerApp::new()),
            AppKind::ControlPanel => Self::ControlPanel(ControlPanelApp::new()),
            AppKind::AutoUpdate => Self::ControlPanel(ControlPanelApp::new_auto_update()),
            AppKind::Notepad => Self::Notepad(NotepadApp::new()),
            AppKind::Calculator => Self::Calculator(CalculatorApp::new()),
        }
    }

    /// Creates a new [`AppInstance::Notepad`] preloaded with the VFS file at `path`.
    pub fn open_notepad_file(path: &str, vfs: &mut Vfs) -> Self {
        Self::Notepad(NotepadApp::from_file(path, vfs))
    }

    /// Returns the logical [`AppKind`] represented by this instance.
    pub fn kind(&self) -> AppKind {
        match self {
            Self::Explorer(_) => AppKind::Explorer,
            Self::Terminal(_) => AppKind::Terminal,
            Self::TaskManager(_) => AppKind::TaskManager,
            Self::DeviceManager(_) => AppKind::DeviceManager,
            Self::ControlPanel(cp) => {
                if cp.active_tab() == ControlPanelTab::AutoUpdate {
                    AppKind::AutoUpdate
                } else {
                    AppKind::ControlPanel
                }
            }
            Self::Notepad(_) => AppKind::Notepad,
            Self::Calculator(_) => AppKind::Calculator,
        }
    }

    /// Returns the localized window title for this running instance.
    pub fn title(&self, lang: Language) -> String {
        match self {
            Self::Notepad(np) => np.window_title(lang),
            other => other.kind().title(lang).to_string(),
        }
    }

    /// Renders this application into its window client `rect` on `canvas`.
    pub fn render(
        &mut self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        font: &FontRenderer<'_>,
        ctx: &mut AppContext<'_>,
        focused: bool,
    ) {
        match self {
            Self::Explorer(app) => app.render(canvas, rect, font, ctx, focused),
            Self::Terminal(app) => app.render(canvas, rect, font, ctx, focused),
            Self::TaskManager(app) => app.render(canvas, rect, font, ctx, focused),
            Self::DeviceManager(app) => app.render(canvas, rect, font, ctx, focused),
            Self::ControlPanel(app) => app.render(canvas, rect, font, ctx, focused),
            Self::Notepad(app) => app.render(canvas, rect, font, ctx, focused),
            Self::Calculator(app) => app.render(canvas, rect, font, ctx, focused),
        }
    }

    /// Processes a mouse/keyboard/scroll `event` within the window client `rect`.
    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        ctx: &mut AppContext<'_>,
    ) -> AppAction {
        match self {
            Self::Explorer(app) => app.handle_input(event, rect, ctx),
            Self::Terminal(app) => app.handle_input(event, rect, ctx),
            Self::TaskManager(app) => app.handle_input(event, rect, ctx),
            Self::DeviceManager(app) => app.handle_input(event, rect, ctx),
            Self::ControlPanel(app) => app.handle_input(event, rect, ctx),
            Self::Notepad(app) => app.handle_input(event, rect, ctx),
            Self::Calculator(app) => app.handle_input(event, rect, ctx),
        }
    }

    pub fn as_explorer_mut(&mut self) -> Option<&mut FileExplorerApp> {
        match self {
            Self::Explorer(app) => Some(app),
            _ => None,
        }
    }

    pub fn as_terminal_mut(&mut self) -> Option<&mut TerminalApp> {
        match self {
            Self::Terminal(app) => Some(app),
            _ => None,
        }
    }

    pub fn as_taskmgr_mut(&mut self) -> Option<&mut TaskManagerApp> {
        match self {
            Self::TaskManager(app) => Some(app),
            _ => None,
        }
    }

    pub fn as_devmgr_mut(&mut self) -> Option<&mut DeviceManagerApp> {
        match self {
            Self::DeviceManager(app) => Some(app),
            _ => None,
        }
    }

    pub fn as_control_panel_mut(&mut self) -> Option<&mut ControlPanelApp> {
        match self {
            Self::ControlPanel(app) => Some(app),
            _ => None,
        }
    }

    pub fn as_notepad_mut(&mut self) -> Option<&mut NotepadApp> {
        match self {
            Self::Notepad(app) => Some(app),
            _ => None,
        }
    }

    pub fn as_calculator_mut(&mut self) -> Option<&mut CalculatorApp> {
        match self {
            Self::Calculator(app) => Some(app),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use alloc::vec;
    use alloc::vec::Vec;
    use aero_wm::ImeMode;
    use astralis_abi::{
        AudioDeviceInfo, BootMode, CpuInfo, DisplayMode, GpuDeviceInfo, MemoryDimmInfo,
        MemoryStats, Modifiers, MouseButtons, NetDeviceInfo, PciDeviceSummary, StorageBus,
        StorageDeviceInfo, UpdateManifest, SLOT_A, SLOT_B,
    };
    use astralis_fs::{FileSystem, MemFs};
    use kernel_sched::{Priority, ProcessId, TaskId, TaskState};

    fn make_test_vfs() -> Vfs {
        let mut vfs = Vfs::new();
        let mut root = MemFs::with_options("AstralisFS", "AstralisOS", 64 * 1024 * 1024, false);
        root.create_dir_all("/users/user/Documents").unwrap();
        root.create_dir_all("/etc").unwrap();
        root.create_dir_all("/updates").unwrap();
        root.write_file("/etc/os-release", b"NAME=\"Astralis OS\"\nVERSION=\"1.0.0\"\n")
            .unwrap();
        root.write_file(
            "/users/user/Documents/Welcome.txt",
            "Welcome to Astralis OS!".as_bytes(),
        )
        .unwrap();
        vfs.mount("/", Box::new(root)).unwrap();

        let boot = MemFs::with_options("FAT32", "ASTRALISESP", 32 * 1024 * 1024, false);
        vfs.mount("/boot", Box::new(boot)).unwrap();

        let tmp = MemFs::with_options("memfs", "Temp", 16 * 1024 * 1024, false);
        vfs.mount("/tmp", Box::new(tmp)).unwrap();
        vfs
    }

    fn make_test_hw() -> HardwareInventory {
        HardwareInventory {
            firmware: Some(BootFirmware::Uefi),
            boot_mode: Some(BootMode::InstalledDisk),
            motherboard_chipset: String::from("Intel Q35 / ICH9 Express"),
            hypervisor: Some(String::from("QEMU / KVM")),
            cpu: CpuInfo {
                vendor: String::from("GenuineIntel"),
                brand: String::from("Intel(R) Core(TM) i7-13700K @ 3.40GHz"),
                family: 6,
                model: 183,
                stepping: 1,
                physical_cores: 4,
                logical_cores: 8,
                base_freq_mhz: 3400,
                tsc_freq_mhz: 3408,
                has_sse42: true,
                has_avx: true,
                has_avx2: true,
                has_aes_ni: true,
                has_x2apic: true,
                has_pat: true,
                has_smep: true,
                has_nx: true,
                temperature_celsius: Some(46),
            },
            memory_stats: MemoryStats {
                total_bytes: 2 * 1024 * 1024 * 1024,
                usable_bytes: 1980 * 1024 * 1024,
                used_bytes: 320 * 1024 * 1024,
                free_bytes: 1660 * 1024 * 1024,
                kernel_heap_used: 12 * 1024 * 1024,
                kernel_heap_total: 64 * 1024 * 1024,
                page_size: 4096,
            },
            dimms: vec![
                MemoryDimmInfo {
                    slot_locator: String::from("DIMM_A1"),
                    memory_type: String::from("DDR5"),
                    size_mib: 1024,
                    speed_mts: 5600,
                    manufacturer: String::from("Samsung"),
                    part_number: String::from("M323R2GA3BB0"),
                },
                MemoryDimmInfo {
                    slot_locator: String::from("DIMM_B1"),
                    memory_type: String::from("DDR4"),
                    size_mib: 1024,
                    speed_mts: 3200,
                    manufacturer: String::from("SK Hynix"),
                    part_number: String::from("HMA81GU6JJR8N"),
                },
            ],
            gpus: vec![GpuDeviceInfo {
                vendor_id: 0x15AD,
                device_id: 0x0405,
                vendor_name: String::from("VMware"),
                model_name: String::from("VMware SVGA II Adapter"),
                architecture: String::from("SVGA3D"),
                driver_name: String::from("astralis-svga2"),
                vram_bytes: 64 * 1024 * 1024,
                bar0_phys: 0xFD00_0000,
                vram_phys: 0xE000_0000,
                pat_wc_enabled: true,
                current_mode: DisplayMode::new(1280, 800, 32, 60),
                hw_cursor_supported: true,
                dirty_rect_supported: true,
            }],
            storage_devices: vec![
                StorageDeviceInfo {
                    id: 0,
                    name: String::from("nvme0n1"),
                    model: String::from("Astralis NVMe SSD 256GB"),
                    serial: String::from("AST-NVME-001"),
                    bus: StorageBus::Nvme,
                    sector_size: 512,
                    total_sectors: 262_144,
                    read_only: false,
                    removable: false,
                    is_ssd: true,
                    link_speed: String::from("PCIe Gen4 x4"),
                },
                StorageDeviceInfo {
                    id: 1,
                    name: String::from("sda"),
                    model: String::from("QEMU HARDDISK SATA3"),
                    serial: String::from("QM00001"),
                    bus: StorageBus::AhciSata,
                    sector_size: 512,
                    total_sectors: 524_288,
                    read_only: false,
                    removable: false,
                    is_ssd: true,
                    link_speed: String::from("6.0 Gbps (SATA III)"),
                },
                StorageDeviceInfo {
                    id: 2,
                    name: String::from("sr0"),
                    model: String::from("QEMU DVD-ROM"),
                    serial: String::from("QM-CD0"),
                    bus: StorageBus::Satapi,
                    sector_size: 2048,
                    total_sectors: 32_768,
                    read_only: true,
                    removable: true,
                    is_ssd: false,
                    link_speed: String::from("1.5 Gbps"),
                },
            ],
            net_devices: vec![NetDeviceInfo {
                name: String::from("eth0"),
                driver_name: String::from("e1000e"),
                vendor_id: 0x8086,
                device_id: 0x10D3,
                mac: [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
                link_up: true,
                speed_mbps: 1000,
                ipv4_addr: Some([10, 0, 2, 15]),
                subnet_mask: Some([255, 255, 255, 0]),
                gateway: Some([10, 0, 2, 2]),
                dns_server: Some([10, 0, 2, 3]),
                tx_packets: 128,
                rx_packets: 256,
            }],
            audio_devices: vec![AudioDeviceInfo {
                name: String::from("Intel HD Audio"),
                codec_name: String::from("Realtek ALC897"),
                vendor_id: 0x8086,
                device_id: 0x2668,
                sample_rate_hz: 48_000,
                channels: 2,
                muted: false,
                volume_percent: 80,
            }],
            pci_devices: vec![
                PciDeviceSummary {
                    bus: 0,
                    device: 2,
                    function: 0,
                    vendor_id: 0x15AD,
                    device_id: 0x0405,
                    class_code: 0x03,
                    subclass: 0x00,
                    prog_if: 0x00,
                    revision: 0x00,
                    irq_line: 11,
                    description: String::from("VMware SVGA II Display Controller"),
                    driver_bound: Some(String::from("astralis-svga2")),
                },
                PciDeviceSummary {
                    bus: 0,
                    device: 3,
                    function: 0,
                    vendor_id: 0x8086,
                    device_id: 0x10D3,
                    class_code: 0x02,
                    subclass: 0x00,
                    prog_if: 0x00,
                    revision: 0x00,
                    irq_line: 10,
                    description: String::from("Intel 82574L Gigabit Ethernet"),
                    driver_bound: Some(String::from("e1000e")),
                },
            ],
        }
    }

    fn make_test_tasks() -> Vec<TaskInfo> {
        vec![
            TaskInfo {
                pid: ProcessId::new(0),
                tid: TaskId::new(0),
                name: String::from("idle/0"),
                state: TaskState::Running,
                priority: Priority::Idle,
                cpu_ticks: 9000,
                memory_kb: 0,
                core_id: 0,
            },
            TaskInfo {
                pid: ProcessId::new(1),
                tid: TaskId::new(1),
                name: String::from("aero-dwm"),
                state: TaskState::Running,
                priority: Priority::High,
                cpu_ticks: 1420,
                memory_kb: 24576,
                core_id: 0,
            },
            TaskInfo {
                pid: ProcessId::new(2),
                tid: TaskId::new(2),
                name: String::from("astralis-updater"),
                state: TaskState::Sleeping,
                priority: Priority::Normal,
                cpu_ticks: 120,
                memory_kb: 4096,
                core_id: 1,
            },
        ]
    }

    fn make_test_dmesg() -> Vec<String> {
        vec![
            String::from("[0.001] [INIT] Astralis OS 1.0.0 x86_64 kernel booted via UEFI"),
            String::from("[0.042] [OK] ACPI MADT: 4 cores initialized"),
            String::from("[0.115] [OK] SMBIOS Type 17: 2 DDR DIMMs detected"),
            String::from("[0.220] [WARN] Optional Wi-Fi firmware absent; using e1000e"),
        ]
    }

    fn make_cpu_history() -> Vec<u8> {
        (0..60u16).map(|i| ((i * 7 + 15) % 85) as u8 + 5).collect()
    }

    fn click_at(x: i32, y: i32) -> (InputEvent, InputEvent) {
        let down = InputEvent::MouseButton {
            buttons: MouseButtons {
                left: true,
                right: false,
                middle: false,
            },
            x,
            y,
        };
        let up = InputEvent::MouseButton {
            buttons: MouseButtons::default(),
            x,
            y,
        };
        (down, up)
    }

    fn key_down(code: KeyCode, ch: Option<char>) -> InputEvent {
        InputEvent::KeyDown {
            code,
            ch,
            modifiers: Modifiers::default(),
        }
    }

    #[test]
    fn terminal_executes_all_builtin_commands_against_real_vfs_and_hw() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1024, 768), (1280, 720), (1280, 800), (1440, 900)];
        let upd_status = UpdateStatus::UpToDate {
            current_version: String::from("1.0.0"),
        };

        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 120,
        };

        let mut term = TerminalApp::new();

        // Filesystem CRUD: mkdir, cd, pwd, write, ls, cat, touch, rm
        assert_eq!(term.execute_line("mkdir /sandbox", &mut ctx), AppAction::None);
        assert_eq!(term.execute_line("cd /sandbox", &mut ctx), AppAction::None);
        assert_eq!(term.cwd(), "/sandbox");
        assert_eq!(term.execute_line("pwd", &mut ctx), AppAction::None);
        assert!(term.output_lines().contains(&"/sandbox"));

        assert_eq!(
            term.execute_line("write hello.txt Astralis Aero Shell!", &mut ctx),
            AppAction::None
        );
        assert_eq!(term.execute_line("ls", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("hello.txt")));

        assert_eq!(term.execute_line("cat hello.txt", &mut ctx), AppAction::None);
        assert!(term.output_lines().contains(&"Astralis Aero Shell!"));

        assert_eq!(term.execute_line("touch scratch.tmp", &mut ctx), AppAction::None);
        assert!(ctx.vfs.exists("/sandbox/scratch.tmp"));
        assert_eq!(term.execute_line("rm scratch.tmp", &mut ctx), AppAction::None);
        assert!(!ctx.vfs.exists("/sandbox/scratch.tmp"));

        // System & Hardware telemetry commands
        assert_eq!(term.execute_line("lscpu", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("i7-13700K")));
        assert!(term.output_lines().iter().any(|l| l.contains("AVX2")));
        assert!(term.output_lines().iter().any(|l| l.contains("46 C")));

        assert_eq!(term.execute_line("lspci", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("15ad:0405")));

        assert_eq!(term.execute_line("lsblk", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("nvme0n1")));
        assert!(term.output_lines().iter().any(|l| l.contains("SATA (AHCI)")));

        assert_eq!(term.execute_line("mem", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("DDR5")));
        assert!(term.output_lines().iter().any(|l| l.contains("5600 MT/s")));

        assert_eq!(term.execute_line("ps", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("aero-dwm")));

        assert_eq!(term.execute_line("uname -a", &mut ctx), AppAction::None);
        assert!(term
            .output_lines()
            .iter()
            .any(|l| l.contains("Astralis OS 1.0.0") && l.contains("UEFI") && l.contains("SLOT_A")));

        assert_eq!(term.execute_line("dmesg", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("ACPI MADT")));

        assert_eq!(term.execute_line("ifconfig", &mut ctx), AppAction::None);
        assert!(term.output_lines().iter().any(|l| l.contains("10.0.2.15")));

        // Action-emitting commands
        assert_eq!(
            term.execute_line("ping 10.0.2.2", &mut ctx),
            AppAction::PingHost([10, 0, 2, 2])
        );
        term.push_output("64 bytes from 10.0.2.2: icmp_seq=1 time=1ms");
        assert!(term.output_lines().iter().any(|l| l.contains("icmp_seq=1")));

        assert_eq!(
            term.execute_line("lang en", &mut ctx),
            AppAction::SetLanguage(Language::English)
        );
        assert_eq!(
            term.execute_line("theme emerald", &mut ctx),
            AppAction::SetTheme(AeroThemeColor::Emerald)
        );
        assert_eq!(
            term.execute_line("update check", &mut ctx),
            AppAction::CheckForUpdates
        );
        assert_eq!(
            term.execute_line("update apply offline", &mut ctx),
            AppAction::ApplyUpdate {
                offline_path: Some(String::from("/updates/astralis-1.0.1.aupd")),
            }
        );
        assert_eq!(term.execute_line("reboot", &mut ctx), AppAction::Reboot);
        assert_eq!(term.execute_line("shutdown", &mut ctx), AppAction::Shutdown);
        assert_eq!(term.execute_line("clear", &mut ctx), AppAction::None);
        assert!(term.output_lines().is_empty());
    }

    #[test]
    fn explorer_creates_entries_lists_them_and_double_click_opens_in_notepad() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1280, 800)];
        let upd_status = UpdateStatus::Idle;

        let mut explorer = FileExplorerApp::new();
        explorer.navigate("/tmp", &mut vfs);
        assert_eq!(explorer.current_path(), "/tmp");

        let folder_path = explorer.create_new_folder(&mut vfs).unwrap();
        assert_eq!(folder_path, "/tmp/NewFolder");
        assert!(vfs.exists("/tmp/NewFolder"));

        let file_path = explorer.create_new_file(&mut vfs).unwrap();
        assert_eq!(file_path, "/tmp/NewFile.txt");
        assert!(vfs.exists("/tmp/NewFile.txt"));

        // Folders sorted first (index 0: NewFolder), then files (index 1: NewFile.txt)
        assert_eq!(explorer.entries().len(), 2);
        assert!(explorer.entries()[0].is_dir);
        assert_eq!(explorer.entries()[0].name, "NewFolder");
        assert!(!explorer.entries()[1].is_dir);
        assert_eq!(explorer.entries()[1].name, "NewFile.txt");

        let rect = Rect::new(0, 0, 720, 480);
        // Row 1 (NewFile.txt) sits in list_area: addr(34) + toolbar(32) + header(24) + 2 + 1*24 = y=116
        let click_x = 240;
        let click_y = 34 + 32 + 24 + 2 + 24 + 10;

        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 10,
        };

        // First click selects NewFile.txt
        let (d1, u1) = click_at(click_x, click_y);
        assert_eq!(explorer.handle_input(d1, rect, &mut ctx), AppAction::None);
        assert_eq!(explorer.handle_input(u1, rect, &mut ctx), AppAction::None);
        assert_eq!(explorer.selected_index(), Some(1));

        // Second click within double-click window opens it in Notepad!
        ctx.tick = 20;
        let (d2, u2) = click_at(click_x, click_y);
        let action = explorer.handle_input(d2, rect, &mut ctx);
        let _ = explorer.handle_input(u2, rect, &mut ctx);
        assert_eq!(
            action,
            AppAction::OpenFileInNotepad(String::from("/tmp/NewFile.txt"))
        );

        // Double-click folder row 0 navigates into /tmp/NewFolder
        let folder_y = 34 + 32 + 24 + 2 + 10;
        ctx.tick = 100;
        let (fd1, fu1) = click_at(click_x, folder_y);
        let _ = explorer.handle_input(fd1, rect, &mut ctx);
        let _ = explorer.handle_input(fu1, rect, &mut ctx);
        ctx.tick = 110;
        let (fd2, fu2) = click_at(click_x, folder_y);
        let _ = explorer.handle_input(fd2, rect, &mut ctx);
        let _ = explorer.handle_input(fu2, rect, &mut ctx);
        assert_eq!(explorer.current_path(), "/tmp/NewFolder");
    }

    #[test]
    fn notepad_types_korean_astralis_via_2beolsik_ime_and_saves_to_vfs() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1280, 800)];
        let upd_status = UpdateStatus::Idle;

        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 1,
        };

        let mut notepad = NotepadApp::new();
        assert_eq!(notepad.ime_mode(), ImeMode::Hangul);
        notepad.set_file_path("/users/user/Documents/korean.txt");

        let rect = Rect::new(0, 0, 640, 440);
        // 2-Beolsik keystrokes for "아스트랄리스": d k t m x m f k f f l t m
        for ch in "dktmxmfkffltm".chars() {
            notepad.handle_input(key_down(KeyCode::A, Some(ch)), rect, &mut ctx);
        }
        assert!(notepad.is_dirty());
        assert_eq!(notepad.text(), "아스트랄리스");

        // Press Ctrl+S -> flushes final syllable and writes to VFS!
        notepad.handle_input(
            InputEvent::KeyDown {
                code: KeyCode::S,
                ch: Some('s'),
                modifiers: Modifiers {
                    ctrl: true,
                    ..Modifiers::default()
                },
            },
            rect,
            &mut ctx,
        );
        assert!(!notepad.is_dirty());

        let saved_bytes = ctx.vfs.read_file("/users/user/Documents/korean.txt").unwrap();
        let saved_str = String::from_utf8(saved_bytes).unwrap();
        assert_eq!(saved_str, "아스트랄리스");
    }

    #[test]
    fn calculator_computes_exact_arithmetic_and_handles_div_by_zero() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1280, 800)];
        let upd_status = UpdateStatus::Idle;
        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 0,
        };

        let mut calc = CalculatorApp::new();
        let rect = Rect::new(0, 0, 320, 420);

        // 125 + 375 = 500 via keyboard events
        for ch in "125+375=".chars() {
            calc.handle_input(key_down(KeyCode::Unknown(0), Some(ch)), rect, &mut ctx);
        }
        assert!(!calc.has_error());
        assert_eq!(calc.display_text(Language::English), "500");

        // 144 / 12 = 12
        calc.press_key(CalcKey::Clear);
        for ch in "144/12=".chars() {
            calc.handle_input(key_down(KeyCode::Unknown(0), Some(ch)), rect, &mut ctx);
        }
        assert_eq!(calc.display_text(Language::English), "12");

        // Exact decimal fixed-point: 0.1 + 0.2 = 0.3
        calc.press_key(CalcKey::Clear);
        for ch in "0.1+0.2=".chars() {
            calc.handle_input(key_down(KeyCode::Unknown(0), Some(ch)), rect, &mut ctx);
        }
        assert_eq!(calc.display_text(Language::English), "0.3");

        // Divide by zero protection
        calc.press_key(CalcKey::Clear);
        for ch in "99/0=".chars() {
            calc.handle_input(key_down(KeyCode::Unknown(0), Some(ch)), rect, &mut ctx);
        }
        assert!(calc.has_error());
        assert_eq!(calc.error(), Some(CalcError::DivZero));
        assert_eq!(calc.display_text(Language::Korean), "0으로 나눌 수 없습니다");
        assert_eq!(calc.display_text(Language::English), "Cannot divide by zero");

        // Safe recovery on next digit press
        calc.press_key(CalcKey::Digit(7));
        assert!(!calc.has_error());
        assert_eq!(calc.display_text(Language::English), "7");
    }

    #[test]
    fn control_panel_auto_update_and_taskmgr_actions() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1024, 768), (1280, 720), (1280, 800), (1440, 900)];
        let upd_status = UpdateStatus::Available(UpdateManifest {
            version: String::from("1.0.1"),
            channel: String::from("stable"),
            release_date: String::from("2026-12-26"),
            release_notes_ko: String::from("안정성 개선 및 Aero 글래스 최적화"),
            release_notes_en: String::from("Stability & Aero Glass optimizations"),
            package_url: String::from("http://10.0.2.2:8080/astralis-1.0.1.aupd"),
            package_size: 4 * 1024 * 1024,
            sha256_hex: String::from("0123456789abcdef"),
            signature_hex: String::from("abcdef0123456789"),
            min_compatible_version: String::from("1.0.0"),
        });

        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 600,
        };

        // Launching AppKind::AutoUpdate opens ControlPanel directly on AutoUpdate tab
        let mut app = AppInstance::new(AppKind::AutoUpdate);
        assert_eq!(app.kind(), AppKind::AutoUpdate);
        assert_eq!(
            app.as_control_panel_mut().unwrap().active_tab(),
            ControlPanelTab::AutoUpdate
        );

        let rect = Rect::new(0, 0, 720, 480);
        // Bottom 3 Auto-Update action buttons sit at y = 480 - 10 - 32 = 438, height 28
        let btn_y = 448;
        let (c1, c2) = click_at(60, btn_y);
        assert_eq!(app.handle_input(c1, rect, &mut ctx), AppAction::CheckForUpdates);
        let _ = app.handle_input(c2, rect, &mut ctx);

        let (l1, l2) = click_at(360, btn_y);
        assert_eq!(
            app.handle_input(l1, rect, &mut ctx),
            AppAction::ApplyUpdate {
                offline_path: Some(String::from("/updates/astralis-1.0.1.aupd")),
            }
        );
        let _ = app.handle_input(l2, rect, &mut ctx);

        let (i1, i2) = click_at(640, btn_y);
        assert_eq!(
            app.handle_input(i1, rect, &mut ctx),
            AppAction::ApplyUpdate { offline_path: None }
        );
        let _ = app.handle_input(i2, rect, &mut ctx);

        // Task Manager: arrow down to PID 1 ("aero-dwm") and press Delete -> KillTask(1)
        let mut tm = TaskManagerApp::new();
        tm.handle_input(key_down(KeyCode::ArrowDown, None), rect, &mut ctx);
        assert_eq!(
            tm.handle_input(key_down(KeyCode::Delete, None), rect, &mut ctx),
            AppAction::KillTask(1)
        );
    }

    #[test]
    fn all_7_apps_render_at_720x480_in_korean_and_english_without_panicking() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1024, 768), (1280, 720), (1280, 800), (1440, 900)];
        let font = FontRenderer::fallback();
        let rect = Rect::new(0, 0, 720, 480);

        let update_states = [
            UpdateStatus::Idle,
            UpdateStatus::Checking,
            UpdateStatus::UpToDate {
                current_version: String::from("1.0.0"),
            },
            UpdateStatus::Downloading {
                progress_percent: 64,
            },
            UpdateStatus::Verifying,
            UpdateStatus::StagingToSlot {
                target_slot: SLOT_B,
                progress_percent: 80,
            },
            UpdateStatus::ReadyToReboot {
                target_slot: SLOT_B,
                new_version: String::from("1.0.1"),
            },
            UpdateStatus::Failed(String::from("network timeout")),
        ];

        let mut fb = vec![0xFF00_0000u32; 720 * 480];

        for lang in [Language::Korean, Language::English] {
            for kind in AppKind::ALL {
                let mut app = AppInstance::new(kind);
                let mut ctx = AppContext {
                    vfs: &mut vfs,
                    hw: &hw,
                    tasks: &tasks,
                    cpu_history: &cpu_hist,
                    dmesg: &dmesg,
                    language: lang,
                    theme: AeroThemeColor::Sky,
                    blur_radius: 6,
                    glass_opacity: 185,
                    resolution: (1280, 800),
                    available_resolutions: &res_list,
                    time: SystemTime::default(),
                    update_status: &update_states[0],
                    active_slot: SLOT_A,
                    firmware: BootFirmware::Uefi,
                    os_version: "1.0.0",
                    tick: 120,
                };

                fb.fill(0xFF00_0000);
                {
                    let mut canvas = Canvas::from_tight(&mut fb, 720, 480);
                    app.render(&mut canvas, rect, &font, &mut ctx, true);
                }
                let drawn = fb.iter().filter(|&&px| px != 0xFF00_0000).count();
                assert!(
                    drawn > 50_000,
                    "app {:?} ({:?}) rendered too few pixels: {}",
                    kind,
                    lang,
                    drawn
                );

                // Exercise all sub-tabs/views cleanly
                match &mut app {
                    AppInstance::Explorer(ex) => {
                        ex.open_computer_view(ctx.vfs);
                        let mut canvas = Canvas::from_tight(&mut fb, 720, 480);
                        ex.render(&mut canvas, rect, &font, &mut ctx, true);
                    }
                    AppInstance::TaskManager(tm) => {
                        for tab in [
                            TaskManagerTab::Processes,
                            TaskManagerTab::Performance,
                            TaskManagerTab::KernelLog,
                        ] {
                            tm.set_tab(tab);
                            let mut canvas = Canvas::from_tight(&mut fb, 720, 480);
                            tm.render(&mut canvas, rect, &font, &mut ctx, true);
                        }
                    }
                    AppInstance::ControlPanel(cp) => {
                        for tab in [
                            ControlPanelTab::Personalization,
                            ControlPanelTab::DisplayLanguage,
                            ControlPanelTab::AutoUpdate,
                            ControlPanelTab::About,
                        ] {
                            cp.set_tab(tab);
                            let mut canvas = Canvas::from_tight(&mut fb, 720, 480);
                            cp.render(&mut canvas, rect, &font, &mut ctx, true);
                        }
                        cp.set_tab(ControlPanelTab::AutoUpdate);
                        for st in &update_states {
                            ctx.update_status = st;
                            let mut canvas = Canvas::from_tight(&mut fb, 720, 480);
                            cp.render(&mut canvas, rect, &font, &mut ctx, true);
                        }
                    }
                    AppInstance::DeviceManager(dm) => {
                        for node in [
                            DeviceNodeId::CpuItem,
                            DeviceNodeId::MemoryDimm(0),
                            DeviceNodeId::GpuItem(0),
                            DeviceNodeId::StorageItem(0),
                            DeviceNodeId::SystemBoard,
                            DeviceNodeId::PciItem(0),
                            DeviceNodeId::NetItem(0),
                            DeviceNodeId::AudioItem(0),
                        ] {
                            dm.select_node(node);
                            let mut canvas = Canvas::from_tight(&mut fb, 720, 480);
                            dm.render(&mut canvas, rect, &font, &mut ctx, true);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn control_panel_personalization_display_language_and_ready_reboot() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1024, 768), (1280, 720), (1280, 800), (1440, 900)];
        let ready_status = UpdateStatus::ReadyToReboot {
            target_slot: SLOT_B,
            new_version: String::from("1.0.1"),
        };

        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &ready_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 100,
        };

        let rect = Rect::new(0, 0, 720, 480);
        let mut cp = ControlPanelApp::new();
        assert_eq!(cp.active_tab(), ControlPanelTab::Personalization);

        // Click 3rd theme swatch (Aurora)
        let (d, u) = click_at(260, 100);
        assert_eq!(cp.handle_input(d, rect, &mut ctx), AppAction::SetTheme(AeroThemeColor::Aurora));
        let _ = cp.handle_input(u, rect, &mut ctx);

        // Click Blur slider (~midway -> around 7)
        let (bd, bu) = click_at(300, 255);
        assert!(matches!(cp.handle_input(bd, rect, &mut ctx), AppAction::SetBlur(v) if v <= 14));
        let _ = cp.handle_input(bu, rect, &mut ctx);

        // Click Opacity slider (~midway -> 80..=240)
        let (od, ou) = click_at(300, 315);
        assert!(matches!(
            cp.handle_input(od, rect, &mut ctx),
            AppAction::SetOpacity(v) if (80..=240).contains(&v)
        ));
        let _ = cp.handle_input(ou, rect, &mut ctx);

        // Switch to Display & Language tab (index 1)
        cp.set_tab(ControlPanelTab::DisplayLanguage);
        // Click 4th resolution row (1440x900): res_card.y = 42, row 3 at y = 42 + 64 + 90 = 196
        let (rd, ru) = click_at(100, 204);
        assert_eq!(cp.handle_input(rd, rect, &mut ctx), AppAction::None);
        let _ = cp.handle_input(ru, rect, &mut ctx);

        // Click Apply button (bottom-right of res_card: res_card.right() = 354, bottom() = 470)
        let (ad, au) = click_at(300, 444);
        assert_eq!(cp.handle_input(ad, rect, &mut ctx), AppAction::SetResolution(1440, 900));
        let _ = cp.handle_input(au, rect, &mut ctx);

        // Click English button on right card (lang_card.x = 366, lang_en_btn y = 42 + 52 + 36 + 12 = 142)
        let (ed, eu) = click_at(450, 155);
        assert_eq!(cp.handle_input(ed, rect, &mut ctx), AppAction::SetLanguage(Language::English));
        let _ = cp.handle_input(eu, rect, &mut ctx);

        // Switch to AutoUpdate with ReadyToReboot -> Install/Restart button triggers Reboot!
        cp.set_tab(ControlPanelTab::AutoUpdate);
        let (rb1, rb2) = click_at(640, 448);
        assert_eq!(cp.handle_input(rb1, rect, &mut ctx), AppAction::Reboot);
        let _ = cp.handle_input(rb2, rect, &mut ctx);
    }

    #[test]
    fn calculator_mouse_keypad_and_notepad_multiline_ime_editing() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1280, 800)];
        let upd_status = UpdateStatus::Idle;
        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 1,
        };

        // Calculator mouse click: 7 * 6 = 42, negate -> -42, backspace -> -4
        let mut calc = CalculatorApp::new();
        let crect = Rect::new(0, 0, 320, 420);
        // Compute button centers: inner=(10,10,300,400), lcd_h=92 -> grid_top=112, grid_h=298
        // cell_w=(300-18)/4=70, cell_h=(298-24)/5=54
        let click_cell = |calc: &mut CalculatorApp, ctx: &mut AppContext<'_>, row: usize, col: usize| {
            let cx = 10 + (col as i32) * 76 + 35;
            let cy = 112 + (row as i32) * 60 + 27;
            let (d, u) = click_at(cx, cy);
            calc.handle_input(d, crect, ctx);
            calc.handle_input(u, crect, ctx);
        };
        click_cell(&mut calc, &mut ctx, 1, 0); // 7
        click_cell(&mut calc, &mut ctx, 1, 3); // ×
        click_cell(&mut calc, &mut ctx, 2, 2); // 6
        click_cell(&mut calc, &mut ctx, 4, 3); // =
        assert_eq!(calc.display_text(Language::English), "42");
        click_cell(&mut calc, &mut ctx, 4, 0); // ±
        assert_eq!(calc.display_text(Language::English), "-42");

        // Notepad multi-line Korean + English toggle + step-by-step Backspace decomposition + reload
        let mut np = NotepadApp::new();
        let nrect = Rect::new(0, 0, 640, 440);
        // Type "한" (g k s) -> Backspace removes ㄴ -> "하" -> Enter -> toggle EN -> "OS"
        for ch in "gks".chars() {
            np.handle_input(key_down(KeyCode::A, Some(ch)), nrect, &mut ctx);
        }
        assert_eq!(np.text(), "한");
        np.handle_input(key_down(KeyCode::Backspace, None), nrect, &mut ctx);
        assert_eq!(np.text(), "하");
        np.handle_input(key_down(KeyCode::Enter, None), nrect, &mut ctx);
        np.handle_input(key_down(KeyCode::HangulToggle, None), nrect, &mut ctx);
        assert_eq!(np.ime_mode(), ImeMode::English);
        for ch in "OS".chars() {
            np.handle_input(key_down(KeyCode::O, Some(ch)), nrect, &mut ctx);
        }
        assert_eq!(np.text(), "하\nOS");
        assert_eq!(np.cursor_position(), (2, 3));

        np.set_file_path("/tmp/multiline.txt");
        let saved = np.save(ctx.vfs).unwrap();
        assert_eq!(saved, "/tmp/multiline.txt");

        let reloaded = AppInstance::open_notepad_file("/tmp/multiline.txt", ctx.vfs);
        assert_eq!(reloaded.kind(), AppKind::Notepad);
        if let AppInstance::Notepad(loaded_np) = reloaded {
            assert_eq!(loaded_np.text(), "하\nOS");
            assert!(!loaded_np.is_dirty());
        } else {
            panic!("expected Notepad instance");
        }
    }

    #[test]
    fn devmgr_tree_navigation_and_explorer_computer_view_toolbar() {
        let mut vfs = make_test_vfs();
        let hw = make_test_hw();
        let tasks = make_test_tasks();
        let cpu_hist = make_cpu_history();
        let dmesg = make_test_dmesg();
        let res_list = [(1280, 800)];
        let upd_status = UpdateStatus::Idle;
        let mut ctx = AppContext {
            vfs: &mut vfs,
            hw: &hw,
            tasks: &tasks,
            cpu_history: &cpu_hist,
            dmesg: &dmesg,
            language: Language::Korean,
            theme: AeroThemeColor::Sky,
            blur_radius: 6,
            glass_opacity: 185,
            resolution: (1280, 800),
            available_resolutions: &res_list,
            time: SystemTime::default(),
            update_status: &upd_status,
            active_slot: SLOT_A,
            firmware: BootFirmware::Uefi,
            os_version: "1.0.0",
            tick: 50,
        };

        let rect = Rect::new(0, 0, 720, 480);

        // Device Manager keyboard navigation down through real hardware inventory nodes
        let mut dm = DeviceManagerApp::new();
        assert_eq!(dm.selected_node(), DeviceNodeId::CpuItem);
        dm.handle_input(key_down(KeyCode::ArrowDown, None), rect, &mut ctx);
        assert_eq!(dm.selected_node(), DeviceNodeId::Category(DeviceCategory::Memory));
        dm.handle_input(key_down(KeyCode::ArrowDown, None), rect, &mut ctx);
        assert_eq!(dm.selected_node(), DeviceNodeId::MemoryDimm(0));

        // Explorer: toolbar NewFolder click, Delete click, and Computer view navigation
        let mut ex = FileExplorerApp::new();
        ex.navigate("/tmp", ctx.vfs);
        // NewFolder button is at (8, 38, 92, 24)
        let (nf1, nf2) = click_at(40, 48);
        ex.handle_input(nf1, rect, &mut ctx);
        ex.handle_input(nf2, rect, &mut ctx);
        assert!(ctx.vfs.exists("/tmp/NewFolder"));
        // Delete button is at (8+92+6+92+6 = 204, 38, 72, 24)
        let (dl1, dl2) = click_at(230, 48);
        ex.handle_input(dl1, rect, &mut ctx);
        ex.handle_input(dl2, rect, &mut ctx);
        assert!(!ctx.vfs.exists("/tmp/NewFolder"));

        // Click "내 컴퓨터" sidebar item (row 0 at x=30, y=66+8+12=86)
        let (c1, c2) = click_at(40, 86);
        ex.handle_input(c1, rect, &mut ctx);
        ex.handle_input(c2, rect, &mut ctx);
        assert!(ex.is_computer_view());
    }
}

