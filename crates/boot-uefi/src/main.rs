//! Astralis OS Pure Rust UEFI Bootloader (`BOOTX64.EFI`).
//!
//! Target: `x86_64-unknown-uefi` (zero external crates).
//! Performs:
//! - COM1 (`0x3F8`) serial boot stage tracing
//! - ACPI 2.0/1.0 RSDP & SMBIOS 3.0/2.x Entry Point discovery
//! - UEFI GOP 32bpp linear framebuffer mode selection (`1280x800` preferred)
//! - A/B slot `BOOT.CFG` watchdog selection, persistence, and automatic rollback
//! - ELF64 higher-half kernel + optional `INITRD.IMG` loading
//! - UEFI `GetMemoryMap` + `ExitBootServices` retry loop and region normalization
//! - Fresh 4-level PML4 page table construction (HHDM + identity trampoline +
//!   framebuffer MMIO + ELF `PT_LOAD` segments + 128 KiB guard-paged kernel stack)
//! - SysV AMD64 kernel handoff (`rdi = boot_info_hhdm_virt_ptr`, interrupts disabled)

#![no_std]
#![no_main]

extern crate alloc;

mod allocator;
mod elf_loader;
mod fs;
mod gop;
mod mmap;
mod paging;
mod serial;
mod tables;
mod uefi;

use core::arch::asm;
use core::panic::PanicInfo;
use core::ptr;

use astralis_abi::{
    slot_name, BootFirmware, BootInfo, MemoryRegion, BOOT_INFO_MAGIC, BOOT_INFO_VERSION,
    DEFAULT_HHDM_OFFSET,
};

use crate::elf_loader::PhysSpan;
use crate::paging::{
    align_up, enable_nx_if_supported, estimate_required_pt_frames, FramePool, PageTableBuilder,
    FOUR_GIB, PAGE_SIZE_2M, PAGE_SIZE_4K,
};
use crate::uefi::{
    is_error, AllocateType, BootServices, Handle, MemoryType, Status, SystemTable, EFI_LOAD_ERROR,
};

/// 128 KiB higher-half kernel stack (32 x 4 KiB pages).
const KERNEL_STACK_PAGES: usize = 32;
/// 32 KiB buffer for normalized `astralis_abi::MemoryRegion` entries (up to 1365 entries).
const MEMORY_REGION_BUF_PAGES: usize = 8;
/// 64 KiB initial scratch buffer for UEFI `GetMemoryMap`.
const RAW_MMAP_BUF_PAGES: usize = 16;

/// Allocates `pages` zeroed 4 KiB physical pages via UEFI `AllocatePages`.
unsafe fn alloc_zeroed_pages(bs: &BootServices, pages: usize) -> Result<u64, &'static str> {
    let mut phys: u64 = 0;
    let status = (bs.allocate_pages)(
        AllocateType::AllocateAnyPages,
        MemoryType::LoaderData,
        pages,
        &mut phys,
    );
    if is_error(status) || phys == 0 {
        return Err("UEFI AllocatePages failed");
    }
    ptr::write_bytes(phys as *mut u8, 0, pages * (PAGE_SIZE_4K as usize));
    Ok(phys)
}

/// Switches to the freshly built 4-level PML4, pivots to the higher-half 128 KiB
/// kernel stack with SysV AMD64 alignment, and jumps to `entry_virt(boot_info_virt)`.
#[inline(never)]
unsafe fn handoff_to_kernel(
    pml4_phys: u64,
    entry_virt: u64,
    stack_top_virt: u64,
    boot_info_virt: u64,
) -> ! {
    asm!(
        "cli",
        "cld",
        "mov cr3, {pml4}",
        "mov rsp, {stack}",
        "xor rbp, rbp",
        "push 0",
        "jmp {entry}",
        pml4 = in(reg) pml4_phys,
        stack = in(reg) stack_top_virt,
        entry = in(reg) entry_virt,
        in("rdi") boot_info_virt,
        options(noreturn),
    );
}

#[inline(always)]
unsafe fn read_rsp() -> u64 {
    let rsp: u64;
    asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags));
    rsp
}

unsafe fn run_boot(image_handle: Handle, system_table: *mut SystemTable) -> Result<!, &'static str> {
    serial::init();
    serial_println!("[UEFI] Astralis Bootloader v1.0.0 starting...");

    if system_table.is_null() {
        return Err("EFI_SYSTEM_TABLE pointer is null");
    }
    let st = &*system_table;
    if st.boot_services.is_null() {
        return Err("EFI_BOOT_SERVICES pointer is null");
    }
    let bs = &*st.boot_services;

    // Disable UEFI 5-minute boot watchdog timer so interactive installers never reset.
    let _ = (bs.set_watchdog_timer)(0, 0, 0, ptr::null());

    // Activate UEFI pool-backed global allocator for pre-ExitBootServices stages.
    allocator::init(st.boot_services);

    // Stage 1: Discover ACPI & SMBIOS firmware tables.
    let fw_tables = tables::discover_firmware_tables(st);

    // Stage 2: Initialize UEFI GOP framebuffer.
    let framebuffer = gop::init_framebuffer(bs);

    // Stage 3: Open boot volume via LoadedImageProtocol -> DeviceHandle -> SimpleFileSystem.
    let boot_ctx = fs::open_boot_volume(image_handle, bs)?;

    // Stage 4: Parse BOOT.CFG, apply A/B watchdog logic, and load KERNEL.ELF + optional INITRD.IMG.
    let payloads = fs::load_boot_payloads(boot_ctx.root_dir, bs)?;
    let _ = ((*boot_ctx.root_dir).close)(boot_ctx.root_dir);

    // Stage 5: Parse ELF64 and load PT_LOAD segments into physical pages, then release raw ELF buffer.
    let kernel = elf_loader::load_kernel_elf(payloads.kernel_raw.as_slice(), bs)?;
    let _ = (bs.free_pages)(payloads.kernel_raw.phys_addr, payloads.kernel_raw.num_pages);

    // Stage 6: Pre-allocate physical buffers required after ExitBootServices.
    let stack_phys = alloc_zeroed_pages(bs, KERNEL_STACK_PAGES)?;
    let boot_info_phys = alloc_zeroed_pages(bs, 1)?;
    let mem_regions_phys = alloc_zeroed_pages(bs, MEMORY_REGION_BUF_PAGES)?;
    let raw_mmap_phys = alloc_zeroed_pages(bs, RAW_MMAP_BUF_PAGES)?;

    let probed_max_ram = mmap::probe_max_ram_end(bs);
    let pt_pool_frames = estimate_required_pt_frames(probed_max_ram, kernel.kernel_size);
    let pt_pool_phys = alloc_zeroed_pages(bs, pt_pool_frames)?;

    serial_println!(
        "[UEFI] Pre-allocated post-EBS buffers: stack={:#018x} boot_info={:#018x} pt_pool={:#018x} ({} frames)",
        stack_phys,
        boot_info_phys,
        pt_pool_phys,
        pt_pool_frames
    );

    // Stage 7: Disarm UEFI pool allocator and exit UEFI Boot Services (with UEFI spec retry loop).
    allocator::disable();
    let raw_mmap = mmap::exit_boot_services_with_mmap(
        image_handle,
        bs,
        raw_mmap_phys,
        RAW_MMAP_BUF_PAGES * (PAGE_SIZE_4K as usize),
    )?;
    serial_println!("[UEFI] ExitBootServices succeeded (interrupts disabled)");

    // Stage 8: Normalize UEFI memory map into sorted, coalesced astralis_abi::MemoryRegion array.
    let max_region_entries =
        (MEMORY_REGION_BUF_PAGES * (PAGE_SIZE_4K as usize)) / core::mem::size_of::<MemoryRegion>();
    let regions_slice =
        core::slice::from_raw_parts_mut(mem_regions_phys as *mut MemoryRegion, max_region_entries);

    let stack_span = PhysSpan {
        base: stack_phys,
        length: (KERNEL_STACK_PAGES as u64) * PAGE_SIZE_4K,
    };
    let initrd_span = if payloads.initrd.byte_len > 0 && payloads.initrd.phys_addr != 0 {
        Some(PhysSpan {
            base: payloads.initrd.phys_addr,
            length: (payloads.initrd.num_pages as u64) * PAGE_SIZE_4K,
        })
    } else {
        None
    };

    let (mem_region_count, max_ram_end) = mmap::build_normalized_memory_map(
        &raw_mmap,
        regions_slice,
        kernel.phys_spans(),
        stack_span,
        initrd_span,
        &framebuffer,
    );

    // Stage 9: Build fresh 4-level PML4 page table.
    let nx_enabled = enable_nx_if_supported();
    let frame_pool = FramePool::new(pt_pool_phys, pt_pool_frames);
    let mut pt = PageTableBuilder::new(frame_pool, nx_enabled)?;

    // 9a. Temporary identity map 0..4 GiB for trampoline safety (+ bootloader image / stack if >4 GiB).
    pt.identity_map_2m_range(0, FOUR_GIB)?;
    let trampoline_addr = handoff_to_kernel as *const () as u64;
    if trampoline_addr >= FOUR_GIB {
        pt.identity_map_2m_range(trampoline_addr, trampoline_addr.saturating_add(PAGE_SIZE_2M))?;
    }
    if boot_ctx.image_base >= FOUR_GIB && boot_ctx.image_size > 0 {
        pt.identity_map_2m_range(
            boot_ctx.image_base,
            boot_ctx.image_base.saturating_add(boot_ctx.image_size),
        )?;
    }
    let current_rsp = read_rsp();
    if current_rsp >= FOUR_GIB {
        pt.identity_map_2m_range(
            current_rsp.saturating_sub(PAGE_SIZE_2M),
            current_rsp.saturating_add(PAGE_SIZE_2M),
        )?;
    }

    // 9b. Higher-Half Direct Map (HHDM) at 0xFFFF_8000_0000_0000 covering 0..max(4 GiB, max_ram_end).
    let hhdm_offset = DEFAULT_HHDM_OFFSET;
    pt.hhdm_map_2m_range(hhdm_offset, 0, max_ram_end)?;

    // Ensure BootInfo, MemoryRegion array, firmware tables, and initrd are definitely HHDM-mapped
    // even if firmware placed a table above `max_ram_end`.
    for &(phys, len) in &[
        (boot_info_phys, PAGE_SIZE_4K),
        (
            mem_regions_phys,
            (MEMORY_REGION_BUF_PAGES as u64) * PAGE_SIZE_4K,
        ),
        (fw_tables.acpi_rsdp_phys, PAGE_SIZE_4K),
        (fw_tables.smbios_eps_phys, PAGE_SIZE_4K),
        (
            payloads.initrd.phys_addr,
            (payloads.initrd.num_pages as u64) * PAGE_SIZE_4K,
        ),
    ] {
        if phys != 0 && len != 0 && phys.saturating_add(len) > max_ram_end {
            pt.hhdm_map_2m_range(hhdm_offset, phys, align_up(phys.saturating_add(len), PAGE_SIZE_2M))?;
        }
    }

    // 9c. Map linear framebuffer MMIO at HHDM + fb_phys.
    pt.map_framebuffer(hhdm_offset, &framebuffer)?;

    // 9d. Map kernel ELF64 PT_LOAD segments at exact p_vaddr with P|W|NX permissions.
    pt.map_kernel(&kernel)?;

    // 9e. Map 128 KiB higher-half kernel stack with 4 KiB unmapped guard page.
    let kernel_stack_top = pt.map_kernel_stack(stack_phys, KERNEL_STACK_PAGES, &kernel)?;

    let pml4_phys = pt.pml4_phys();
    serial_println!(
        "[UEFI] Page tables ready: PML4={:#018x} ({}/{} frames used, NX={})",
        pml4_phys,
        pt.frames_used(),
        pt.frames_total(),
        nx_enabled
    );

    // Stage 10: Populate BootInfo handoff structure.
    let mut boot_info = BootInfo::empty(BootFirmware::Uefi);
    boot_info.magic = BOOT_INFO_MAGIC;
    boot_info.version = BOOT_INFO_VERSION;
    boot_info.firmware = BootFirmware::Uefi;
    boot_info.boot_mode = payloads.boot_mode;
    boot_info.active_slot = payloads.active_slot;
    boot_info.fallback_triggered = payloads.fallback_triggered;
    boot_info.default_lang = payloads.default_lang as u8;
    boot_info.framebuffer = framebuffer;
    boot_info.memory_map_ptr = hhdm_offset.wrapping_add(mem_regions_phys);
    boot_info.memory_map_len = mem_region_count;
    boot_info.acpi_rsdp_phys = fw_tables.acpi_rsdp_phys;
    boot_info.smbios_eps_phys = fw_tables.smbios_eps_phys;
    boot_info.initrd_phys = payloads.initrd.phys_addr;
    boot_info.initrd_len = payloads.initrd.byte_len;
    boot_info.hhdm_offset = hhdm_offset;
    boot_info.kernel_phys_base = kernel.kernel_phys_base;
    boot_info.kernel_size = kernel.kernel_size;
    boot_info.boot_drive_id = boot_ctx.boot_drive_id;

    ptr::write(boot_info_phys as *mut BootInfo, boot_info);
    let boot_info_hhdm_virt = hhdm_offset.wrapping_add(boot_info_phys);

    serial_println!(
        "[UEFI] Handing off to Astralis Kernel: entry={:#018x} stack_top={:#018x} rdi={:#018x} slot={} fallback={}",
        kernel.entry_point,
        kernel_stack_top,
        boot_info_hhdm_virt,
        slot_name(boot_info.active_slot),
        boot_info.fallback_triggered
    );

    handoff_to_kernel(
        pml4_phys,
        kernel.entry_point,
        kernel_stack_top,
        boot_info_hhdm_virt,
    )
}

#[no_mangle]
pub extern "efiapi" fn efi_main(image_handle: Handle, system_table: *mut SystemTable) -> Status {
    match unsafe { run_boot(image_handle, system_table) } {
        Ok(never) => match never {},
        Err(msg) => {
            serial_println!("[UEFI] FATAL BOOT ERROR: {}", msg);
            EFI_LOAD_ERROR
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial_println!("[UEFI] PANIC: {}", info);
    loop {
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}
