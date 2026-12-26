//! UEFI boot volume filesystem I/O, `BOOT.CFG` A/B slot watchdog logic,
//! and kernel/initrd loading from the ESP or El Torito ISO volume.

use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;

use astralis_abi::{slot_name, BootMode, BootSlotConfig, Language, SLOT_A, SLOT_B};

use crate::serial_println;
use crate::uefi::{
    is_error, AllocateType, BlockIoProtocol, BootServices, FileInfoHeader, FileProtocol, Handle,
    LoadedImageProtocol, MemoryType, SimpleFileSystemProtocol, BLOCK_IO_PROTOCOL_GUID,
    EFI_BUFFER_TOO_SMALL, EFI_FILE_MODE_READ, EFI_FILE_MODE_WRITE, FILE_INFO_GUID,
    LOADED_IMAGE_PROTOCOL_GUID, SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
};

const PAGE_SIZE: usize = 4096;

/// Metadata about the running UEFI bootloader image and boot media.
#[derive(Debug, Clone, Copy)]
pub struct BootImageContext {
    pub image_base: u64,
    pub image_size: u64,
    pub boot_drive_id: u32,
    pub root_dir: *mut FileProtocol,
}

/// Raw physical allocation holding a file loaded directly into UEFI pages.
#[derive(Debug, Clone, Copy)]
pub struct PhysicalFileBuffer {
    pub phys_addr: u64,
    pub byte_len: usize,
    pub num_pages: usize,
}

impl PhysicalFileBuffer {
    pub const fn empty() -> Self {
        Self {
            phys_addr: 0,
            byte_len: 0,
            num_pages: 0,
        }
    }

    pub unsafe fn as_slice(&self) -> &[u8] {
        if self.phys_addr == 0 || self.byte_len == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(self.phys_addr as *const u8, self.byte_len)
        }
    }
}

/// Outcome of A/B slot selection and payload loading from the boot volume.
pub struct LoadedBootPayloads {
    pub boot_mode: BootMode,
    pub active_slot: u8,
    pub fallback_triggered: bool,
    pub default_lang: Language,
    pub kernel_raw: PhysicalFileBuffer,
    pub initrd: PhysicalFileBuffer,
}

/// Opens the boot volume via `LoadedImageProtocol -> DeviceHandle -> SimpleFileSystemProtocol`.
pub unsafe fn open_boot_volume(
    image_handle: Handle,
    bs: &BootServices,
) -> Result<BootImageContext, &'static str> {
    let mut loaded_image_ptr: *mut c_void = ptr::null_mut();
    let status = (bs.handle_protocol)(
        image_handle,
        &LOADED_IMAGE_PROTOCOL_GUID,
        &mut loaded_image_ptr,
    );
    if is_error(status) || loaded_image_ptr.is_null() {
        return Err("HandleProtocol(LoadedImageProtocol) failed");
    }

    let loaded_image = &*(loaded_image_ptr as *const LoadedImageProtocol);
    let image_base = loaded_image.image_base as u64;
    let image_size = loaded_image.image_size;
    let device_handle = loaded_image.device_handle;

    serial_println!(
        "[UEFI] LoadedImage: base={:#018x} size={:#x} device_handle={:#018x}",
        image_base,
        image_size,
        device_handle as u64
    );

    // Best-effort MediaId lookup via BlockIoProtocol on boot device handle.
    let mut boot_drive_id: u32 = 0;
    if !device_handle.is_null() {
        let mut block_io_ptr: *mut c_void = ptr::null_mut();
        let st = (bs.handle_protocol)(device_handle, &BLOCK_IO_PROTOCOL_GUID, &mut block_io_ptr);
        if !is_error(st) && !block_io_ptr.is_null() {
            let block_io = &*(block_io_ptr as *const BlockIoProtocol);
            if !block_io.media.is_null() {
                boot_drive_id = (*block_io.media).media_id;
            }
        }
    }

    // Open SimpleFileSystemProtocol from LoadedImage->DeviceHandle.
    let mut sfs_ptr: *mut c_void = ptr::null_mut();
    let mut status = if !device_handle.is_null() {
        (bs.handle_protocol)(
            device_handle,
            &SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
            &mut sfs_ptr,
        )
    } else {
        crate::uefi::EFI_NOT_FOUND
    };

    if is_error(status) || sfs_ptr.is_null() {
        serial_println!(
            "[UEFI] DeviceHandle lacked SimpleFileSystem (status={:#x}); trying LocateProtocol fallback",
            status
        );
        status = (bs.locate_protocol)(
            &SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
            ptr::null_mut(),
            &mut sfs_ptr,
        );
    }

    if is_error(status) || sfs_ptr.is_null() {
        return Err("SimpleFileSystemProtocol unavailable on boot volume");
    }

    let sfs = sfs_ptr as *mut SimpleFileSystemProtocol;
    let mut root_dir: *mut FileProtocol = ptr::null_mut();
    let status = ((*sfs).open_volume)(sfs, &mut root_dir);
    if is_error(status) || root_dir.is_null() {
        return Err("SimpleFileSystemProtocol::OpenVolume failed");
    }

    Ok(BootImageContext {
        image_base,
        image_size,
        boot_drive_id,
        root_dir,
    })
}

/// Encodes an ASCII path into a null-terminated UTF-16 buffer on the stack.
fn encode_utf16_path(ascii: &str, out: &mut [u16; 128]) -> Option<*const u16> {
    if ascii.len() >= out.len() {
        return None;
    }
    for (i, b) in ascii.bytes().enumerate() {
        out[i] = b as u16;
    }
    out[ascii.len()] = 0;
    Some(out.as_ptr())
}

/// Queries the byte size of an open `EFI_FILE_PROTOCOL` via `EFI_FILE_INFO`.
unsafe fn query_file_size(file: *mut FileProtocol) -> Option<usize> {
    let mut buf_size: usize = 0;
    let status = ((*file).get_info)(file, &FILE_INFO_GUID, &mut buf_size, ptr::null_mut());
    if status != EFI_BUFFER_TOO_SMALL && is_error(status) {
        return None;
    }
    if buf_size < core::mem::size_of::<FileInfoHeader>() {
        buf_size = core::mem::size_of::<FileInfoHeader>() + 256;
    }

    let mut info_buf = vec![0u8; buf_size];
    let status = ((*file).get_info)(
        file,
        &FILE_INFO_GUID,
        &mut buf_size,
        info_buf.as_mut_ptr() as *mut c_void,
    );
    if is_error(status) {
        return None;
    }

    let header = ptr::read_unaligned(info_buf.as_ptr() as *const FileInfoHeader);
    usize::try_from(header.file_size).ok()
}

/// Reads a small file (such as `BOOT.CFG`) into a heap `Vec<u8>`.
unsafe fn read_file_vec(root: *mut FileProtocol, path: &str) -> Option<Vec<u8>> {
    let mut path_buf = [0u16; 128];
    let path_u16 = encode_utf16_path(path, &mut path_buf)?;

    let mut file: *mut FileProtocol = ptr::null_mut();
    let status = ((*root).open)(root, &mut file, path_u16, EFI_FILE_MODE_READ, 0);
    if is_error(status) || file.is_null() {
        return None;
    }

    let file_size = match query_file_size(file) {
        Some(sz) => sz,
        None => {
            let _ = ((*file).close)(file);
            return None;
        }
    };

    let mut data = vec![0u8; file_size];
    let mut offset = 0usize;
    while offset < file_size {
        let mut chunk = file_size - offset;
        let st = ((*file).read)(
            file,
            &mut chunk,
            data.as_mut_ptr().add(offset) as *mut c_void,
        );
        if is_error(st) || chunk == 0 {
            let _ = ((*file).close)(file);
            return None;
        }
        offset += chunk;
    }

    let _ = ((*file).close)(file);
    Some(data)
}

/// Best-effort overwrite of an existing file on the ESP (truncating stale tail bytes).
///
/// Silently returns `false` on read-only media (such as El Torito CD-ROM / ISO9660).
unsafe fn write_file_best_effort(root: *mut FileProtocol, path: &str, data: &[u8]) -> bool {
    let mut path_buf = [0u16; 128];
    let Some(path_u16) = encode_utf16_path(path, &mut path_buf) else {
        return false;
    };

    let mut file: *mut FileProtocol = ptr::null_mut();
    let status = ((*root).open)(
        root,
        &mut file,
        path_u16,
        EFI_FILE_MODE_READ | EFI_FILE_MODE_WRITE,
        0,
    );
    if is_error(status) || file.is_null() {
        serial_println!(
            "[UEFI] Note: Cannot open {} for write (status={:#x}; likely read-only media)",
            path,
            status
        );
        return false;
    }

    // Truncate existing file length to 0 before writing so shorter updates leave no trailing garbage.
    let mut info_size: usize = 0;
    let info_st = ((*file).get_info)(file, &FILE_INFO_GUID, &mut info_size, ptr::null_mut());
    if info_st == EFI_BUFFER_TOO_SMALL && info_size >= core::mem::size_of::<FileInfoHeader>() {
        let mut info_buf = vec![0u8; info_size];
        let st = ((*file).get_info)(
            file,
            &FILE_INFO_GUID,
            &mut info_size,
            info_buf.as_mut_ptr() as *mut c_void,
        );
        if !is_error(st) {
            let mut header = ptr::read_unaligned(info_buf.as_ptr() as *const FileInfoHeader);
            header.file_size = 0;
            ptr::write_unaligned(info_buf.as_mut_ptr() as *mut FileInfoHeader, header);
            let _ = ((*file).set_info)(
                file,
                &FILE_INFO_GUID,
                info_size,
                info_buf.as_ptr() as *const c_void,
            );
        }
    }

    let _ = ((*file).set_position)(file, 0);

    let mut offset = 0usize;
    let mut ok = true;
    while offset < data.len() {
        let mut chunk = data.len() - offset;
        let st = ((*file).write)(
            file,
            &mut chunk,
            data.as_ptr().add(offset) as *const c_void,
        );
        if is_error(st) || chunk == 0 {
            serial_println!(
                "[UEFI] Note: Write to {} failed (status={:#x}; ignoring on read-only media)",
                path,
                st
            );
            ok = false;
            break;
        }
        offset += chunk;
    }

    if ok {
        let _ = ((*file).flush)(file);
    }
    let _ = ((*file).close)(file);
    ok
}

/// Reads a large payload (`KERNEL.ELF` or `INITRD.IMG`) directly into page-aligned
/// physical memory allocated via UEFI `AllocatePages`.
unsafe fn read_file_to_pages(
    root: *mut FileProtocol,
    bs: &BootServices,
    path: &str,
) -> Option<PhysicalFileBuffer> {
    let mut path_buf = [0u16; 128];
    let path_u16 = encode_utf16_path(path, &mut path_buf)?;

    let mut file: *mut FileProtocol = ptr::null_mut();
    let status = ((*root).open)(root, &mut file, path_u16, EFI_FILE_MODE_READ, 0);
    if is_error(status) || file.is_null() {
        return None;
    }

    let file_size = match query_file_size(file) {
        Some(sz) if sz > 0 => sz,
        _ => {
            let _ = ((*file).close)(file);
            return None;
        }
    };

    let num_pages = file_size.div_ceil(PAGE_SIZE);
    let mut phys_addr: u64 = 0;
    let alloc_st = (bs.allocate_pages)(
        AllocateType::AllocateAnyPages,
        MemoryType::LoaderData,
        num_pages,
        &mut phys_addr,
    );
    if is_error(alloc_st) || phys_addr == 0 {
        let _ = ((*file).close)(file);
        return None;
    }

    // Zero tail of final page for deterministic memory hygiene.
    let total_bytes = num_pages * PAGE_SIZE;
    if total_bytes > file_size {
        ptr::write_bytes((phys_addr as *mut u8).add(file_size), 0, total_bytes - file_size);
    }

    let mut offset = 0usize;
    while offset < file_size {
        let mut chunk = file_size - offset;
        let st = ((*file).read)(
            file,
            &mut chunk,
            (phys_addr as *mut u8).add(offset) as *mut c_void,
        );
        if is_error(st) || chunk == 0 {
            let _ = ((*file).close)(file);
            let _ = (bs.free_pages)(phys_addr, num_pages);
            return None;
        }
        offset += chunk;
    }

    let _ = ((*file).close)(file);
    Some(PhysicalFileBuffer {
        phys_addr,
        byte_len: file_size,
        num_pages,
    })
}

const fn uefi_initrd_path(slot: u8) -> &'static str {
    if slot == SLOT_B {
        "\\ASTRALIS\\SLOT_B\\INITRD.IMG"
    } else {
        "\\ASTRALIS\\SLOT_A\\INITRD.IMG"
    }
}

/// Executes A/B `BOOT.CFG` parsing, watchdog decrement/rollback, best-effort ESP
/// persistence, and loads `KERNEL.ELF` + optional `INITRD.IMG` into physical pages.
pub unsafe fn load_boot_payloads(
    root: *mut FileProtocol,
    bs: &BootServices,
) -> Result<LoadedBootPayloads, &'static str> {
    const BOOT_CFG_PATH: &str = "\\ASTRALIS\\BOOT.CFG";
    const FALLBACK_KERNEL_PATH: &str = "\\ASTRALIS\\KERNEL.ELF";
    const FALLBACK_INITRD_PATH: &str = "\\ASTRALIS\\INITRD.IMG";

    let mut cfg = match read_file_vec(root, BOOT_CFG_PATH) {
        Some(bytes) => match core::str::from_utf8(&bytes) {
            Ok(text) => match BootSlotConfig::parse(text) {
                Ok(parsed) => {
                    serial_println!(
                        "[UEFI] Parsed {}: mode={} active=SLOT_{} pending={:?} attempts={} lang={}",
                        BOOT_CFG_PATH,
                        parsed.boot_mode.as_str(),
                        slot_name(parsed.active_slot),
                        parsed.pending_slot.map(slot_name),
                        parsed.boot_attempts,
                        parsed.default_lang.code()
                    );
                    parsed
                }
                Err(e) => {
                    serial_println!(
                        "[UEFI] Warning: Failed to parse {} ({}); using LiveInstaller default",
                        BOOT_CFG_PATH,
                        e
                    );
                    BootSlotConfig::default()
                }
            },
            Err(_) => {
                serial_println!(
                    "[UEFI] Warning: {} is not valid UTF-8; using LiveInstaller default",
                    BOOT_CFG_PATH
                );
                BootSlotConfig::default()
            }
        },
        None => {
            serial_println!(
                "[UEFI] {} not found; defaulting to LiveInstaller on SLOT_A",
                BOOT_CFG_PATH
            );
            BootSlotConfig::default()
        }
    };

    // Execute A/B watchdog logic.
    let had_pending = cfg.pending_slot.is_some();
    let (mut selected_slot, mut fallback_triggered) = cfg.select_boot_slot();

    if fallback_triggered {
        serial_println!(
            "[UEFI] Watchdog exhausted (boot_attempts=0): rolling back to SLOT_{} (fallback_triggered=true)",
            slot_name(selected_slot)
        );
    } else if had_pending {
        serial_println!(
            "[UEFI] Booting staged pending SLOT_{} (remaining attempts={})",
            slot_name(selected_slot),
            cfg.boot_attempts
        );
    } else {
        serial_println!("[UEFI] Booting active SLOT_{}", slot_name(selected_slot));
    }

    if had_pending {
        let updated = cfg.serialize();
        if write_file_best_effort(root, BOOT_CFG_PATH, updated.as_bytes()) {
            serial_println!("[UEFI] Persisted updated {} to ESP", BOOT_CFG_PATH);
        }
    }

    // Resolve and load KERNEL.ELF:
    // 1. \ASTRALIS\SLOT_<selected>\KERNEL.ELF
    // 2. If trying a pending slot that is missing, roll back to active slot's KERNEL.ELF
    // 3. Universal fallback \ASTRALIS\KERNEL.ELF
    let primary_kernel_path = BootSlotConfig::uefi_kernel_path(selected_slot);
    let kernel_raw = if let Some(buf) = read_file_to_pages(root, bs, primary_kernel_path) {
        serial_println!(
            "[UEFI] Loaded kernel {} ({} bytes at {:#018x})",
            primary_kernel_path,
            buf.byte_len,
            buf.phys_addr
        );
        buf
    } else {
        serial_println!("[UEFI] {} not found", primary_kernel_path);
        let mut loaded = None;
        if selected_slot != cfg.active_slot {
            let active_path = BootSlotConfig::uefi_kernel_path(cfg.active_slot);
            if let Some(buf) = read_file_to_pages(root, bs, active_path) {
                selected_slot = cfg.active_slot;
                fallback_triggered = true;
                serial_println!(
                    "[UEFI] Pending slot kernel missing; rolled back to {} ({} bytes at {:#018x})",
                    active_path,
                    buf.byte_len,
                    buf.phys_addr
                );
                loaded = Some(buf);
            }
        }
        match loaded {
            Some(buf) => buf,
            None => {
                let buf = read_file_to_pages(root, bs, FALLBACK_KERNEL_PATH)
                    .ok_or("Failed to locate KERNEL.ELF in slot or fallback \\ASTRALIS\\KERNEL.ELF")?;
                serial_println!(
                    "[UEFI] Loaded fallback kernel {} ({} bytes at {:#018x})",
                    FALLBACK_KERNEL_PATH,
                    buf.byte_len,
                    buf.phys_addr
                );
                buf
            }
        }
    };

    // Resolve and load optional INITRD.IMG (slot-specific first, then fallback).
    let slot_initrd_path = uefi_initrd_path(selected_slot);
    let initrd = if let Some(buf) = read_file_to_pages(root, bs, slot_initrd_path) {
        serial_println!(
            "[UEFI] Loaded initrd {} ({} bytes at {:#018x})",
            slot_initrd_path,
            buf.byte_len,
            buf.phys_addr
        );
        buf
    } else if let Some(buf) = read_file_to_pages(root, bs, FALLBACK_INITRD_PATH) {
        serial_println!(
            "[UEFI] Loaded fallback initrd {} ({} bytes at {:#018x})",
            FALLBACK_INITRD_PATH,
            buf.byte_len,
            buf.phys_addr
        );
        buf
    } else {
        serial_println!("[UEFI] Optional INITRD.IMG not present; continuing without initrd");
        PhysicalFileBuffer::empty()
    };

    // Ensure selected_slot is strictly normalized to SLOT_A or SLOT_B.
    let normalized_slot = if selected_slot == SLOT_B { SLOT_B } else { SLOT_A };

    Ok(LoadedBootPayloads {
        boot_mode: cfg.boot_mode,
        active_slot: normalized_slot,
        fallback_triggered,
        default_lang: cfg.default_lang,
        kernel_raw,
        initrd,
    })
}
