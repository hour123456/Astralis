//! Pure Rust `#[repr(C)]` UEFI 2.10 FFI bindings for `x86_64-unknown-uefi`.
//!
//! Zero external crates: defines the exact ABI structs, GUIDs, status codes,
//! Boot Services table, Loaded Image, Simple File System, File Protocol,
//! Graphics Output Protocol, Block I/O Protocol, and Configuration Table.

#![allow(dead_code)]

use core::ffi::c_void;

/// Opaque UEFI handle (`EFI_HANDLE`).
pub type Handle = *mut c_void;

/// UEFI status return code (`EFI_STATUS`). High bit indicates an error.
pub type Status = usize;

/// Physical address (`EFI_PHYSICAL_ADDRESS`).
pub type PhysicalAddress = u64;

/// Virtual address (`EFI_VIRTUAL_ADDRESS`).
pub type VirtualAddress = u64;

/// High-bit error mask on 64-bit UEFI.
pub const EFI_ERROR_BIT: Status = 1usize << 63;

pub const EFI_SUCCESS: Status = 0;
pub const EFI_LOAD_ERROR: Status = EFI_ERROR_BIT | 1;
pub const EFI_INVALID_PARAMETER: Status = EFI_ERROR_BIT | 2;
pub const EFI_UNSUPPORTED: Status = EFI_ERROR_BIT | 3;
pub const EFI_BAD_BUFFER_SIZE: Status = EFI_ERROR_BIT | 4;
pub const EFI_BUFFER_TOO_SMALL: Status = EFI_ERROR_BIT | 5;
pub const EFI_NOT_READY: Status = EFI_ERROR_BIT | 6;
pub const EFI_DEVICE_ERROR: Status = EFI_ERROR_BIT | 7;
pub const EFI_WRITE_PROTECTED: Status = EFI_ERROR_BIT | 8;
pub const EFI_OUT_OF_RESOURCES: Status = EFI_ERROR_BIT | 9;
pub const EFI_VOLUME_CORRUPTED: Status = EFI_ERROR_BIT | 10;
pub const EFI_VOLUME_FULL: Status = EFI_ERROR_BIT | 11;
pub const EFI_NO_MEDIA: Status = EFI_ERROR_BIT | 12;
pub const EFI_MEDIA_CHANGED: Status = EFI_ERROR_BIT | 13;
pub const EFI_NOT_FOUND: Status = EFI_ERROR_BIT | 14;
pub const EFI_ACCESS_DENIED: Status = EFI_ERROR_BIT | 15;

/// Returns `true` if `status` represents an error condition (bit 63 set).
#[inline]
pub const fn is_error(status: Status) -> bool {
    (status & EFI_ERROR_BIT) != 0
}

/// 128-bit UEFI Globally Unique Identifier (`EFI_GUID`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self {
            data1,
            data2,
            data3,
            data4,
        }
    }
}

/// `EFI_LOADED_IMAGE_PROTOCOL_GUID`
pub const LOADED_IMAGE_PROTOCOL_GUID: Guid = Guid::new(
    0x5B1B_31A1,
    0x9562,
    0x11D2,
    [0x8E, 0x3F, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B],
);

/// `EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID`
pub const SIMPLE_FILE_SYSTEM_PROTOCOL_GUID: Guid = Guid::new(
    0x964E_5B22,
    0x6459,
    0x11D2,
    [0x8E, 0x39, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B],
);

/// `EFI_FILE_INFO_ID`
pub const FILE_INFO_GUID: Guid = Guid::new(
    0x0957_6E92,
    0x6D3F,
    0x11D2,
    [0x8E, 0x39, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B],
);

/// `EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID`
pub const GRAPHICS_OUTPUT_PROTOCOL_GUID: Guid = Guid::new(
    0x9042_A9DE,
    0x23DC,
    0x4A38,
    [0x96, 0xFB, 0x7A, 0xDE, 0xD0, 0x80, 0x51, 0x6A],
);

/// `EFI_BLOCK_IO_PROTOCOL_GUID`
pub const BLOCK_IO_PROTOCOL_GUID: Guid = Guid::new(
    0x964E_5B21,
    0x6459,
    0x11D2,
    [0x8E, 0x39, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B],
);

/// `EFI_ACPI_20_TABLE_GUID` (ACPI 2.0+ RSDP)
pub const ACPI_20_TABLE_GUID: Guid = Guid::new(
    0x8868_E871,
    0xE4F1,
    0x11D3,
    [0xBC, 0x22, 0x00, 0x80, 0xC7, 0x3C, 0x88, 0x81],
);

/// `ACPI_TABLE_GUID` (ACPI 1.0 RSDP)
pub const ACPI_10_TABLE_GUID: Guid = Guid::new(
    0xEB9D_2D30,
    0x2D88,
    0x11D3,
    [0x9A, 0x16, 0x00, 0x90, 0x27, 0x3F, 0xC1, 0x4D],
);

/// `SMBIOS3_TABLE_GUID` (SMBIOS 3.0+ Entry Point)
pub const SMBIOS3_TABLE_GUID: Guid = Guid::new(
    0xF2FD_1544,
    0x9794,
    0x4A2C,
    [0x99, 0x2E, 0xE5, 0xBB, 0xCF, 0x20, 0xE3, 0x94],
);

/// `SMBIOS_TABLE_GUID` (SMBIOS 2.x Entry Point)
pub const SMBIOS_TABLE_GUID: Guid = Guid::new(
    0xEB9D_2D31,
    0x2D88,
    0x11D3,
    [0x9A, 0x16, 0x00, 0x90, 0x27, 0x3F, 0xC1, 0x4D],
);

/// Standard 24-byte header prefixing UEFI tables (`EFI_TABLE_HEADER`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TableHeader {
    pub signature: u64,
    pub revision: u32,
    pub header_size: u32,
    pub crc32: u32,
    pub reserved: u32,
}

/// Entry in `SystemTable.configuration_table` (`EFI_CONFIGURATION_TABLE`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigurationTable {
    pub vendor_guid: Guid,
    pub vendor_table: *mut c_void,
}

/// `EFI_SIMPLE_TEXT_OUTPUT_PROTOCOL`
#[repr(C)]
pub struct SimpleTextOutputProtocol {
    pub reset: extern "efiapi" fn(*mut Self, u8) -> Status,
    pub output_string: extern "efiapi" fn(*mut Self, *const u16) -> Status,
    pub test_string: extern "efiapi" fn(*mut Self, *const u16) -> Status,
    pub query_mode: *const c_void,
    pub set_mode: *const c_void,
    pub set_attribute: *const c_void,
    pub clear_screen: extern "efiapi" fn(*mut Self) -> Status,
    pub set_cursor_position: *const c_void,
    pub enable_cursor: *const c_void,
    pub mode: *const c_void,
}

/// `EFI_ALLOCATE_TYPE`
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocateType {
    AllocateAnyPages = 0,
    AllocateMaxAddress = 1,
    AllocateAddress = 2,
}

/// `EFI_MEMORY_TYPE`
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryType {
    ReservedMemoryType = 0,
    LoaderCode = 1,
    LoaderData = 2,
    BootServicesCode = 3,
    BootServicesData = 4,
    RuntimeServicesCode = 5,
    RuntimeServicesData = 6,
    ConventionalMemory = 7,
    UnusableMemory = 8,
    AcpiReclaimMemory = 9,
    AcpiMemoryNvs = 10,
    MemoryMappedIo = 11,
    MemoryMappedIoPortSpace = 12,
    PalCode = 13,
    PersistentMemory = 14,
}

/// `EFI_LOCATE_SEARCH_TYPE`
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocateSearchType {
    AllHandles = 0,
    ByRegisterNotify = 1,
    ByProtocol = 2,
}

/// `EFI_MEMORY_DESCRIPTOR` (40 bytes minimum; always step by firmware `descriptor_size`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MemoryDescriptor {
    pub memory_type: u32,
    pub pad: u32,
    pub physical_start: PhysicalAddress,
    pub virtual_start: VirtualAddress,
    pub number_of_pages: u64,
    pub attribute: u64,
}

/// `EFI_SYSTEM_TABLE`
#[repr(C)]
pub struct SystemTable {
    pub hdr: TableHeader,
    pub firmware_vendor: *const u16,
    pub firmware_revision: u32,
    pub _pad0: u32,
    pub console_in_handle: Handle,
    pub con_in: *mut c_void,
    pub console_out_handle: Handle,
    pub con_out: *mut SimpleTextOutputProtocol,
    pub standard_error_handle: Handle,
    pub std_err: *mut SimpleTextOutputProtocol,
    pub runtime_services: *mut c_void,
    pub boot_services: *mut BootServices,
    pub number_of_table_entries: usize,
    pub configuration_table: *const ConfigurationTable,
}

/// `EFI_BOOT_SERVICES` (exact slot layout per UEFI 2.10 Section 4.4.1).
#[repr(C)]
pub struct BootServices {
    pub hdr: TableHeader,

    // Task Priority Services
    pub raise_tpl: *const c_void,
    pub restore_tpl: *const c_void,

    // Memory Services
    pub allocate_pages:
        extern "efiapi" fn(AllocateType, MemoryType, usize, *mut PhysicalAddress) -> Status,
    pub free_pages: extern "efiapi" fn(PhysicalAddress, usize) -> Status,
    pub get_memory_map: extern "efiapi" fn(
        *mut usize,
        *mut MemoryDescriptor,
        *mut usize,
        *mut usize,
        *mut u32,
    ) -> Status,
    pub allocate_pool: extern "efiapi" fn(MemoryType, usize, *mut *mut c_void) -> Status,
    pub free_pool: extern "efiapi" fn(*mut c_void) -> Status,

    // Event & Timer Services
    pub create_event: *const c_void,
    pub set_timer: *const c_void,
    pub wait_for_event: *const c_void,
    pub signal_event: *const c_void,
    pub close_event: *const c_void,
    pub check_event: *const c_void,

    // Protocol Handler Services
    pub install_protocol_interface: *const c_void,
    pub reinstall_protocol_interface: *const c_void,
    pub uninstall_protocol_interface: *const c_void,
    pub handle_protocol: extern "efiapi" fn(Handle, *const Guid, *mut *mut c_void) -> Status,
    pub reserved: *mut c_void,
    pub register_protocol_notify: *const c_void,
    pub locate_handle: *const c_void,
    pub locate_device_path: *const c_void,
    pub install_configuration_table: *const c_void,

    // Image Services
    pub load_image: *const c_void,
    pub start_image: *const c_void,
    pub exit: *const c_void,
    pub unload_image: *const c_void,
    pub exit_boot_services: extern "efiapi" fn(Handle, usize) -> Status,

    // Miscellaneous Services
    pub get_next_monotonic_count: *const c_void,
    pub stall: extern "efiapi" fn(usize) -> Status,
    pub set_watchdog_timer: extern "efiapi" fn(usize, u64, usize, *const u16) -> Status,

    // DriverSupport Services
    pub connect_controller: *const c_void,
    pub disconnect_controller: *const c_void,

    // Open and Close Protocol Services
    pub open_protocol:
        extern "efiapi" fn(Handle, *const Guid, *mut *mut c_void, Handle, Handle, u32) -> Status,
    pub close_protocol: extern "efiapi" fn(Handle, *const Guid, Handle, Handle) -> Status,
    pub open_protocol_information: *const c_void,

    // Library Services
    pub protocols_per_handle: *const c_void,
    pub locate_handle_buffer: extern "efiapi" fn(
        LocateSearchType,
        *const Guid,
        *mut c_void,
        *mut usize,
        *mut *mut Handle,
    ) -> Status,
    pub locate_protocol: extern "efiapi" fn(*const Guid, *mut c_void, *mut *mut c_void) -> Status,
    pub install_multiple_protocol_interfaces: *const c_void,
    pub uninstall_multiple_protocol_interfaces: *const c_void,

    // 32-bit CRC Services
    pub calculate_crc32: *const c_void,

    // Miscellaneous Services
    pub copy_mem: *const c_void,
    pub set_mem: *const c_void,
    pub create_event_ex: *const c_void,
}

/// `EFI_LOADED_IMAGE_PROTOCOL` (UEFI 2.10 Section 9.1).
#[repr(C)]
pub struct LoadedImageProtocol {
    pub revision: u32,
    pub _pad0: u32,
    pub parent_handle: Handle,
    pub system_table: *mut SystemTable,
    pub device_handle: Handle,
    pub file_path: *mut c_void,
    pub reserved: *mut c_void,
    pub load_options_size: u32,
    pub _pad1: u32,
    pub load_options: *mut c_void,
    pub image_base: *mut c_void,
    pub image_size: u64,
    pub image_code_type: MemoryType,
    pub image_data_type: MemoryType,
    pub unload: *const c_void,
}

/// `EFI_SIMPLE_FILE_SYSTEM_PROTOCOL` (UEFI 2.10 Section 13.4).
#[repr(C)]
pub struct SimpleFileSystemProtocol {
    pub revision: u64,
    pub open_volume: extern "efiapi" fn(*mut Self, *mut *mut FileProtocol) -> Status,
}

pub const EFI_FILE_MODE_READ: u64 = 0x0000_0000_0000_0001;
pub const EFI_FILE_MODE_WRITE: u64 = 0x0000_0000_0000_0002;
pub const EFI_FILE_MODE_CREATE: u64 = 0x8000_0000_0000_0000;

/// `EFI_FILE_PROTOCOL` (UEFI 2.10 Section 13.5).
#[repr(C)]
pub struct FileProtocol {
    pub revision: u64,
    pub open:
        extern "efiapi" fn(*mut Self, *mut *mut FileProtocol, *const u16, u64, u64) -> Status,
    pub close: extern "efiapi" fn(*mut Self) -> Status,
    pub delete: extern "efiapi" fn(*mut Self) -> Status,
    pub read: extern "efiapi" fn(*mut Self, *mut usize, *mut c_void) -> Status,
    pub write: extern "efiapi" fn(*mut Self, *mut usize, *const c_void) -> Status,
    pub get_position: extern "efiapi" fn(*mut Self, *mut u64) -> Status,
    pub set_position: extern "efiapi" fn(*mut Self, u64) -> Status,
    pub get_info: extern "efiapi" fn(*mut Self, *const Guid, *mut usize, *mut c_void) -> Status,
    pub set_info: extern "efiapi" fn(*mut Self, *const Guid, usize, *const c_void) -> Status,
    pub flush: extern "efiapi" fn(*mut Self) -> Status,
}

/// `EFI_TIME` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Time {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub pad1: u8,
    pub nanosecond: u32,
    pub time_zone: i16,
    pub daylight: u8,
    pub pad2: u8,
}

/// Fixed-size prefix of `EFI_FILE_INFO` (80 bytes, followed by UTF-16 `FileName[]`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FileInfoHeader {
    pub size: u64,
    pub file_size: u64,
    pub physical_size: u64,
    pub create_time: Time,
    pub last_access_time: Time,
    pub modification_time: Time,
    pub attribute: u64,
}

/// `EFI_GRAPHICS_PIXEL_FORMAT`
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsPixelFormat {
    RedGreenBlueReserved8BitPerColor = 0,
    BlueGreenRedReserved8BitPerColor = 1,
    BitMask = 2,
    BltOnly = 3,
    FormatMax = 4,
}

/// `EFI_PIXEL_BITMASK`
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PixelBitmask {
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub reserved_mask: u32,
}

/// `EFI_GRAPHICS_OUTPUT_MODE_INFORMATION`
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GraphicsOutputModeInformation {
    pub version: u32,
    pub horizontal_resolution: u32,
    pub vertical_resolution: u32,
    pub pixel_format: GraphicsPixelFormat,
    pub pixel_information: PixelBitmask,
    pub pixels_per_scan_line: u32,
}

/// `EFI_GRAPHICS_OUTPUT_PROTOCOL_MODE`
#[repr(C)]
pub struct GraphicsOutputProtocolMode {
    pub max_mode: u32,
    pub mode: u32,
    pub info: *const GraphicsOutputModeInformation,
    pub size_of_info: usize,
    pub frame_buffer_base: PhysicalAddress,
    pub frame_buffer_size: usize,
}

/// `EFI_GRAPHICS_OUTPUT_PROTOCOL` (UEFI 2.10 Section 12.9).
#[repr(C)]
pub struct GraphicsOutputProtocol {
    pub query_mode: extern "efiapi" fn(
        *mut Self,
        u32,
        *mut usize,
        *mut *const GraphicsOutputModeInformation,
    ) -> Status,
    pub set_mode: extern "efiapi" fn(*mut Self, u32) -> Status,
    pub blt: *const c_void,
    pub mode: *mut GraphicsOutputProtocolMode,
}

/// `EFI_BLOCK_IO_MEDIA`
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BlockIoMedia {
    pub media_id: u32,
    pub removable_media: u8,
    pub media_present: u8,
    pub logical_partition: u8,
    pub read_only: u8,
    pub write_caching: u8,
    pub _pad: [u8; 3],
    pub block_size: u32,
    pub io_align: u32,
    pub last_block: u64,
}

/// `EFI_BLOCK_IO_PROTOCOL` (minimal prefix to read `MediaId`).
#[repr(C)]
pub struct BlockIoProtocol {
    pub revision: u64,
    pub media: *const BlockIoMedia,
}

// Compile-time ABI sanity assertions for x86-64 UEFI table sizes.
const _: () = {
    assert!(core::mem::size_of::<TableHeader>() == 24);
    assert!(core::mem::size_of::<ConfigurationTable>() == 24);
    assert!(core::mem::size_of::<SystemTable>() == 120);
    assert!(core::mem::size_of::<BootServices>() == 376);
    assert!(core::mem::size_of::<MemoryDescriptor>() == 40);
    assert!(core::mem::size_of::<FileInfoHeader>() == 80);
    assert!(core::mem::size_of::<GraphicsOutputProtocolMode>() == 40);
};
