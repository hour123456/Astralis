//! Astralis OS Legacy BIOS Bootloader Stage 2 (`bios_stage.bin`).
//!
//! Entry begins at `_start` in [`stage1`] (16-bit Real Mode at `0x7C00`),
//! transitions through Protected Mode into 64-bit Long Mode, and calls
//! [`bios_stage2_main`] in pure 64-bit Rust.

#![no_std]
#![no_main]

mod stage1;

use core::alloc::{GlobalAlloc, Layout};
use core::panic::PanicInfo;

use astralis_abi::{
    BootFirmware, BootInfo, Elf64File, FramebufferInfo, MemoryKind, MemoryRegion,
    DEFAULT_HHDM_OFFSET,
};
use boot_bios::firmware::{scan_acpi_rsdp, scan_smbios_eps};
use boot_bios::header::{
    BiosBootHeader, Stage1Handoff, VbeModeInfo, E820_BUFFER_PHYS, E820_MAX_ENTRIES,
    RAW_INITRD_PHYS, RAW_KERNEL_PHYS, STAGE1_HANDOFF_PHYS, STAGE1_HEADER_PHYS, VBE_MODE_INFO_PHYS,
};
use boot_bios::memory::{align_down, align_up, MemoryMapBuilder, PhysBumpAllocator, RawE820Entry};
use boot_bios::paging::PageTableBuilder;
use boot_bios::serial_println;

/// 128 KiB kernel bootstrap stack (satisfies >= 64 KiB contract and matches `boot-uefi`).
const KERNEL_STACK_PAGES: usize = 32;
const KERNEL_STACK_BYTES: u64 = (KERNEL_STACK_PAGES as u64) * 4096;
/// Preferred physical floor for Stage 2 kernel/page-table allocations (32 MiB),
/// safely above the raw ELF buffer (`0x0020_0000`) and initrd (`0x0100_0000`).
const ALLOC_PREFERRED_FLOOR: u64 = 0x0200_0000;
/// Threshold below which kernel `PT_LOAD` segments are placed in a single contiguous block.
const MAX_CONTIGUOUS_KERNEL_SPAN: u64 = 64 * 1024 * 1024;

/// Embedded patchable `BiosBootHeader` placed at exact file offset `0x0008` (`0x7C08`).
#[used]
#[no_mangle]
#[link_section = ".bios_header"]
pub static BIOS_BOOT_HEADER: BiosBootHeader = BiosBootHeader::default_iso();

struct StubAllocator;

unsafe impl GlobalAlloc for StubAllocator {
    unsafe fn alloc(&self, _layout: Layout) -> *mut u8 {
        core::ptr::null_mut()
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOCATOR: StubAllocator = StubAllocator;

/// 64-bit Long Mode Rust Stage 2 entry point called from `stage1_lm64`.
#[no_mangle]
pub extern "C" fn bios_stage2_main() -> ! {
    unsafe { run_stage2() }
}

unsafe fn run_stage2() -> ! {
    let header = core::ptr::read_unaligned(STAGE1_HEADER_PHYS as *const BiosBootHeader);
    let handoff = core::ptr::read_volatile(STAGE1_HANDOFF_PHYS as *const Stage1Handoff);

    let boot_drive = handoff.boot_drive & 0xFF;
    let selected_slot = handoff.selected_slot;
    let fallback_triggered = handoff.fallback_triggered != 0;
    let nx_supported = handoff.nx_supported != 0;
    let raw_kernel_bytes = handoff.kernel_bytes as usize;
    let initrd_bytes = handoff.initrd_bytes as usize;
    let e820_count = (handoff.e820_count as usize).min(E820_MAX_ENTRIES);
    let sector_size = header.sector_size;

    serial_println!(
        "[BIOS] Stage2 64-bit: drive=0x{:02x} sector={}B slot={} fallback={} e820={}",
        boot_drive,
        sector_size,
        if selected_slot == 1 { "B" } else { "A" },
        fallback_triggered,
        e820_count
    );

    if !header.is_valid() {
        halt_error("invalid BiosBootHeader magic/version");
    }
    if raw_kernel_bytes == 0 {
        halt_error("kernel_bytes == 0 (unpatched BiosBootHeader)");
    }

    // 1. Scan Legacy BIOS low memory (EBDA + 0xE0000..0xFFFFF) for ACPI RSDP and SMBIOS.
    let acpi_rsdp_phys = scan_acpi_rsdp();
    let smbios_eps_phys = scan_smbios_eps();
    serial_println!(
        "[BIOS] Firmware tables: ACPI_RSDP=0x{:x} SMBIOS_EPS=0x{:x}",
        acpi_rsdp_phys,
        smbios_eps_phys
    );

    // 2. Decode VBE framebuffer info saved at 0x5800 (or graceful headless empty).
    let framebuffer = if handoff.vbe_valid != 0 {
        let vbe = core::ptr::read_unaligned(VBE_MODE_INFO_PHYS as *const VbeModeInfo);
        let fb = vbe.to_framebuffer_info(DEFAULT_HHDM_OFFSET);
        if fb.is_valid() {
            serial_println!(
                "[BIOS] Framebuffer: {}x{}x{} stride={} phys=0x{:x}",
                fb.width,
                fb.height,
                fb.bpp,
                fb.stride,
                fb.phys_addr
            );
        }
        fb
    } else {
        serial_println!("[BIOS] Framebuffer: none (headless)");
        FramebufferInfo::empty()
    };

    // 3. Parse E820 entries from 0x5000 into normalized `MemoryRegion` table.
    let raw_e820 = core::slice::from_raw_parts(E820_BUFFER_PHYS as *const RawE820Entry, e820_count);
    let mut mem_map = MemoryMapBuilder::new();
    mem_map.load_e820(raw_e820);
    if mem_map.as_slice().is_empty() {
        halt_error("E820 memory map empty");
    }

    // Reserve low 1 MiB (IVT/BDA/EBDA/SMP trampoline/ROM) so kernel never allocates frames there.
    mem_map.reserve_range(0, 0x0010_0000, MemoryKind::Reserved);

    // 4. Parse the loaded raw ELF64 kernel image at 0x0020_0000.
    let raw_elf = core::slice::from_raw_parts(RAW_KERNEL_PHYS as *const u8, raw_kernel_bytes);
    let elf = match Elf64File::parse(raw_elf) {
        Ok(f) => f,
        Err(e) => {
            serial_println!("[BIOS] ERR: ELF64 parse failed: {}", e);
            halt_forever();
        }
    };
    let Some((min_vaddr, max_vaddr)) = elf.virtual_bounds() else {
        halt_error("ELF64 has no PT_LOAD segments");
    };
    let virt_base = align_down(min_vaddr, 4096);
    let virt_end = align_up(max_vaddr, 4096);
    let kernel_span = virt_end - virt_base;
    let kernel_entry = elf.entry_point();

    serial_println!(
        "[BIOS] ELF64: entry=0x{:x} vaddr=0x{:x}..0x{:x} ({} KiB)",
        kernel_entry,
        virt_base,
        virt_end,
        kernel_span / 1024
    );

    // 5. Choose non-overlapping physical allocation window above raw ELF & initrd.
    let raw_kernel_end = align_up(RAW_KERNEL_PHYS + raw_kernel_bytes as u64, 4096);
    let initrd_end = if initrd_bytes > 0 {
        align_up(RAW_INITRD_PHYS + initrd_bytes as u64, 4096)
    } else {
        0
    };
    let min_safe_floor = raw_kernel_end.max(initrd_end).max(0x0040_0000);
    let preferred_floor = ALLOC_PREFERRED_FLOOR.max(min_safe_floor);

    // Estimate memory needed for kernel segments + page tables (~1 MiB) + 128 KiB stack + BootInfo.
    let estimated_need = kernel_span.min(MAX_CONTIGUOUS_KERNEL_SPAN) + 2 * 1024 * 1024;
    let (alloc_start, alloc_limit) = mem_map
        .find_usable_region(preferred_floor, estimated_need)
        .or_else(|| mem_map.find_usable_region(min_safe_floor, estimated_need))
        .unwrap_or_else(|| halt_error("no usable E820 region for kernel & page tables"));

    let mut phys_alloc = PhysBumpAllocator::new(alloc_start, alloc_limit);

    // 6. Build final 4-level PML4 page table (identity 0..4 GiB + HHDM + framebuffer MMIO).
    let mut pt = PageTableBuilder::new(&mut phys_alloc, nx_supported)
        .unwrap_or_else(|| halt_error("failed to allocate PML4"));
    pt.map_identity_4gib(&mut phys_alloc)
        .unwrap_or_else(|| halt_error("failed to map identity 0..4GiB"));
    let hhdm_span = pt
        .map_hhdm(&mut phys_alloc, mem_map.max_phys_end)
        .unwrap_or_else(|| halt_error("failed to map HHDM"));
    pt.map_framebuffer_mmio(&mut phys_alloc, framebuffer.phys_addr, framebuffer.size, hhdm_span)
        .unwrap_or_else(|| halt_error("failed to map framebuffer MMIO"));

    // 7. Allocate physical memory for kernel PT_LOAD segments, copy data, zero BSS, and map.
    let (kernel_phys_base, kernel_phys_end, kernel_size) = if kernel_span <= MAX_CONTIGUOUS_KERNEL_SPAN {
        let pages = (kernel_span / 4096) as usize;
        let base_phys = phys_alloc
            .alloc_zeroed_pages(pages)
            .unwrap_or_else(|| halt_error("out of RAM allocating kernel segments"));

        for seg in elf.load_segments() {
            if seg.mem_size == 0 {
                continue;
            }
            let dst_phys = base_phys + (seg.vaddr - virt_base);
            if !seg.data.is_empty() {
                core::ptr::copy_nonoverlapping(
                    seg.data.as_ptr(),
                    dst_phys as *mut u8,
                    seg.data.len(),
                );
            }
            // BSS tail is already zeroed by `alloc_zeroed_pages`.

            let seg_vstart = align_down(seg.vaddr, 4096);
            let seg_vend = align_up(seg.vaddr + seg.mem_size, 4096);
            let mut v = seg_vstart;
            while v < seg_vend {
                let p = base_phys + (v - virt_base);
                pt.map_4k(&mut phys_alloc, v, p, seg.is_writable(), seg.is_executable())
                    .unwrap_or_else(|| halt_error("failed to map kernel 4K page"));
                v += 4096;
            }
        }

        (base_phys, base_phys + kernel_span, kernel_span as usize)
    } else {
        // Fallback for sparse ELF layouts with virtual gaps > 64 MiB: allocate per segment.
        let mut first_phys = u64::MAX;
        let mut last_phys = 0u64;
        let mut total_mapped = 0usize;

        for seg in elf.load_segments() {
            if seg.mem_size == 0 {
                continue;
            }
            let seg_vstart = align_down(seg.vaddr, 4096);
            let seg_vend = align_up(seg.vaddr + seg.mem_size, 4096);
            let pages = ((seg_vend - seg_vstart) / 4096) as usize;
            let seg_phys = phys_alloc
                .alloc_zeroed_pages(pages)
                .unwrap_or_else(|| halt_error("out of RAM allocating sparse ELF segment"));

            if seg_phys < first_phys {
                first_phys = seg_phys;
            }
            let seg_phys_end = seg_phys + (pages as u64) * 4096;
            if seg_phys_end > last_phys {
                last_phys = seg_phys_end;
            }
            total_mapped += pages * 4096;

            let page_off = seg.vaddr - seg_vstart;
            if !seg.data.is_empty() {
                core::ptr::copy_nonoverlapping(
                    seg.data.as_ptr(),
                    (seg_phys + page_off) as *mut u8,
                    seg.data.len(),
                );
            }

            let mut v = seg_vstart;
            let mut p = seg_phys;
            while v < seg_vend {
                pt.map_4k(&mut phys_alloc, v, p, seg.is_writable(), seg.is_executable())
                    .unwrap_or_else(|| halt_error("failed to map sparse kernel 4K page"));
                v += 4096;
                p += 4096;
            }
        }

        (first_phys, last_phys, total_mapped)
    };

    // 8. Allocate final BootInfo, MemoryRegion table, guard page, and 128 KiB mapped kernel stack.
    let boot_info_phys = phys_alloc
        .alloc_zeroed_pages(1)
        .unwrap_or_else(|| halt_error("failed to allocate BootInfo page"));
    let regions_bytes =
        core::mem::size_of::<MemoryRegion>() * boot_bios::memory::MAX_MEMORY_REGIONS;
    let regions_pages = (regions_bytes + 4095) / 4096;
    let regions_phys = phys_alloc
        .alloc_zeroed_pages(regions_pages)
        .unwrap_or_else(|| halt_error("failed to allocate MemoryRegion table"));

    // Leave a 4 KiB guard page between metadata tables and the kernel stack bottom.
    let _guard_page = phys_alloc
        .alloc_zeroed_pages(1)
        .unwrap_or_else(|| halt_error("failed to allocate stack guard page"));
    let stack_phys = phys_alloc
        .alloc_zeroed_pages(KERNEL_STACK_PAGES)
        .unwrap_or_else(|| halt_error("failed to allocate kernel stack"));
    let stack_top_hhdm = DEFAULT_HHDM_OFFSET + stack_phys + KERNEL_STACK_BYTES;

    // 9. Carve out strictly disjoint bootloader, kernel, initrd, and framebuffer ranges from Usable RAM.
    let boot_alloc_start = phys_alloc.range_start();
    let boot_alloc_end = phys_alloc.range_end();

    if boot_alloc_start < kernel_phys_base {
        mem_map.reserve_range(
            boot_alloc_start,
            kernel_phys_base,
            MemoryKind::BootloaderReclaimable,
        );
    }
    mem_map.reserve_range(kernel_phys_base, kernel_phys_end, MemoryKind::KernelAndModules);
    if kernel_phys_end < boot_alloc_end {
        mem_map.reserve_range(
            kernel_phys_end,
            boot_alloc_end,
            MemoryKind::BootloaderReclaimable,
        );
    }
    if initrd_bytes > 0 {
        mem_map.reserve_range(RAW_INITRD_PHYS, initrd_end, MemoryKind::KernelAndModules);
    }
    if framebuffer.is_valid() {
        let fb_end = align_up(framebuffer.phys_addr + framebuffer.size as u64, 4096);
        mem_map.reserve_range(
            align_down(framebuffer.phys_addr, 4096),
            fb_end,
            MemoryKind::Framebuffer,
        );
    }

    // Copy normalized MemoryRegion entries into the dedicated physical buffer.
    let final_regions = mem_map.as_slice();
    let dst_regions = core::slice::from_raw_parts_mut(
        regions_phys as *mut MemoryRegion,
        final_regions.len(),
    );
    dst_regions.copy_from_slice(final_regions);

    // 10. Populate unified `astralis_abi::BootInfo` struct.
    let mut boot_info = BootInfo::empty(BootFirmware::LegacyBios);
    boot_info.boot_mode = header.decoded_boot_mode();
    boot_info.active_slot = selected_slot;
    boot_info.fallback_triggered = fallback_triggered;
    boot_info.framebuffer = framebuffer;
    boot_info.memory_map_ptr = DEFAULT_HHDM_OFFSET + regions_phys;
    boot_info.memory_map_len = final_regions.len();
    boot_info.acpi_rsdp_phys = acpi_rsdp_phys;
    boot_info.smbios_eps_phys = smbios_eps_phys;
    boot_info.initrd_phys = if initrd_bytes > 0 { RAW_INITRD_PHYS } else { 0 };
    boot_info.initrd_len = initrd_bytes;
    boot_info.hhdm_offset = DEFAULT_HHDM_OFFSET;
    boot_info.kernel_phys_base = kernel_phys_base;
    boot_info.kernel_size = kernel_size;
    boot_info.boot_drive_id = boot_drive;

    core::ptr::write(boot_info_phys as *mut BootInfo, boot_info);

    let boot_info_hhdm = DEFAULT_HHDM_OFFSET + boot_info_phys;
    let pml4_phys = pt.pml4_phys();

    serial_println!(
        "[BIOS] Handoff: pml4=0x{:x} boot_info=0x{:x} stack=0x{:x} -> entry=0x{:x}",
        pml4_phys,
        boot_info_hhdm,
        stack_top_hhdm,
        kernel_entry
    );

    jump_to_kernel(boot_info_hhdm, pml4_phys, stack_top_hhdm, kernel_entry)
}

/// Switches to the final PML4 and mapped kernel stack, disables interrupts, and
/// transfers control to the ELF64 kernel using SysV AMD64 (`rdi = boot_info_hhdm`).
#[inline(never)]
unsafe fn jump_to_kernel(
    boot_info_hhdm: u64,
    pml4_phys: u64,
    stack_top_hhdm: u64,
    kernel_entry: u64,
) -> ! {
    core::arch::asm!(
        "cli",
        "mov cr3, {pml4}",
        "mov rsp, {stack}",
        "xor rbp, rbp",
        "push 0",
        "jmp {entry}",
        in("rdi") boot_info_hhdm,
        pml4 = in(reg) pml4_phys,
        stack = in(reg) stack_top_hhdm,
        entry = in(reg) kernel_entry,
        options(noreturn),
    );
}

fn halt_error(msg: &str) -> ! {
    serial_println!("[BIOS] FATAL: {}", msg);
    halt_forever()
}

fn halt_forever() -> ! {
    loop {
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial_println!("[BIOS] PANIC: {}", info);
    halt_forever()
}
