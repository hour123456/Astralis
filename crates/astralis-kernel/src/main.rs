//! Astralis OS 64-bit Higher-Half Bare-Metal Kernel Entry (`_start`).
//!
//! Boot handoff contract (satisfied by both `boot-uefi` and `boot-bios`):
//! - Linked at `0xFFFF_FFFF_8000_0000` with 4 KiB W^X `PT_LOAD` segments
//! - Entered in 64-bit Long Mode with interrupts disabled (`IF = 0`), SysV AMD64 ABI,
//!   128 KiB mapped stack, and `rdi = boot_info_hhdm_virt_ptr`
//! - Higher-Half Direct Map (`HHDM`) covers `0..max(4 GiB, max_ram_end)` + framebuffer + initrd

#![no_std]
#![no_main]

extern crate alloc;

mod config;
mod interrupts;
mod runtime;
mod serial_cmd;
mod storage;

use core::panic::PanicInfo;

use astralis_abi::{BootInfo, MemoryRegion, BOOT_INFO_MAGIC};
use kernel_arch::cpu;
use kernel_arch::gdt;
use kernel_arch::idt;
use kernel_arch::port;
use kernel_arch::serial_println;
use kernel_arch::syscall;
use kernel_mm::AstralisAllocator;

/// Global kernel slab + coalescing free-list heap allocator.
#[global_allocator]
static ALLOCATOR: AstralisAllocator = AstralisAllocator::new();

/// Maximum number of `MemoryRegion` entries copied onto the early boot stack before
/// initializing the physical frame allocator.
const MAX_BOOT_MEM_REGIONS: usize = 256;

/// Heap sizing candidates (in MiB), tried from largest to smallest so the kernel reserves
/// a generous 64–96 MiB heap on >= 256 MiB systems and scales cleanly on smaller VMs.
const HEAP_CANDIDATES_MIB: &[usize] = &[96, 64, 48, 32, 16, 8];

#[inline(always)]
fn read_rsp() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let rsp: u64;
        core::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags));
        rsp
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Allocates a generous contiguous kernel heap from the physical frame allocator,
/// mapped through the bootloader's Higher-Half Direct Map (HHDM).
fn init_kernel_heap(hhdm_offset: u64) -> Result<(u64, usize), &'static str> {
    let stats = kernel_mm::frame_stats();
    let free_mib = (stats.free_bytes / (1024 * 1024)) as usize;

    // Keep at least half of free RAM available for DMA rings, page tables, and future processes,
    // while preferring 96 MiB on >= 384 MiB RAM and 64 MiB on >= 192 MiB RAM.
    let preferred_cap_mib = if free_mib >= 384 {
        96
    } else if free_mib >= 160 {
        64
    } else {
        (free_mib / 2).max(8)
    };

    for &cand_mib in HEAP_CANDIDATES_MIB {
        if cand_mib > preferred_cap_mib && cand_mib > 8 {
            continue;
        }
        let bytes = cand_mib * 1024 * 1024;
        let pages = bytes / kernel_mm::PAGE_SIZE;
        // Align to 2 MiB (512 pages) when possible, falling back to 4 KiB alignment.
        let phys_opt = kernel_mm::alloc_contiguous(pages, 512)
            .or_else(|| kernel_mm::alloc_contiguous(pages, 1));
        if let Some(phys) = phys_opt {
            let virt = hhdm_offset.wrapping_add(phys);
            unsafe {
                ALLOCATOR.init(virt as usize, bytes);
            }
            ALLOCATOR.register_as_global_stats_source();
            return Ok((phys, bytes));
        }
    }

    Err("Unable to allocate contiguous physical RAM for kernel heap")
}

/// Higher-half 64-bit bare-metal kernel entry point jumped to by `boot-uefi` and `boot-bios`.
#[no_mangle]
#[link_section = ".text._start"]
pub extern "C" fn _start(boot_info_ptr: *const BootInfo) -> ! {
    cpu::cli();

    // 1. Initialize COM1 (0x3F8, 115200 8N1) serial diagnostics immediately.
    port::init_serial();
    serial_println!("[ASTRALIS] Kernel _start entered (higher-half 64-bit)");

    // 2. Validate BootInfo pointer and magic, then copy BootInfo & MemoryRegions safely
    //    before mutating any memory or initializing allocators.
    if boot_info_ptr.is_null() {
        fatal_halt("BootInfo pointer is null");
    }
    let boot_info = unsafe { core::ptr::read(boot_info_ptr) };
    if boot_info.magic != BOOT_INFO_MAGIC || !boot_info.is_valid() {
        serial_println!(
            "[ASTRALIS] FATAL: Invalid BootInfo magic={:#018x} (expected {:#018x})",
            boot_info.magic,
            BOOT_INFO_MAGIC
        );
        fatal_halt("BootInfo magic mismatch");
    }

    let mut copied_regions = [MemoryRegion::new(0, 0, astralis_abi::MemoryKind::Reserved); MAX_BOOT_MEM_REGIONS];
    let region_count = boot_info.memory_map_len.min(MAX_BOOT_MEM_REGIONS);
    if boot_info.memory_map_ptr != 0 && region_count > 0 {
        let src = unsafe {
            core::slice::from_raw_parts(
                boot_info.memory_map_ptr as *const MemoryRegion,
                region_count,
            )
        };
        copied_regions[..region_count].copy_from_slice(src);
    }

    // 3. Initialize BSP GDT/TSS (with dedicated IST1 #DF & IST2 #NMI stacks), IDT, and SYSCALL MSRs.
    let rsp_now = read_rsp();
    gdt::init_bsp(rsp_now);
    idt::init();
    syscall::init_bsp(rsp_now);

    // 4. Enable CPUID-guarded SSE/AVX/XSAVE/NX/SMEP/FSGSBASE + IA32_PAT Write-Combining (WC).
    let enabled_cpu = cpu::enable_cpu_features();
    serial_println!(
        "[ASTRALIS] CPU features: sse={} avx={} xsave={} nx={} smep={} pat_wc={}",
        enabled_cpu.sse_enabled,
        enabled_cpu.avx_enabled,
        enabled_cpu.xsave_enabled,
        enabled_cpu.nx_enabled,
        enabled_cpu.smep_enabled,
        enabled_cpu.pat_wc_enabled,
    );

    // 5. Initialize global HHDM, active 4-level kernel page table mapper, and 64-bit physical frame allocator.
    let cr3_phys = kernel_mm::read_cr3();
    unsafe {
        kernel_mm::init_kernel_page_table(cr3_phys, boot_info.hhdm_offset);
    }
    if let Err(err) =
        unsafe { kernel_mm::init_global_from_regions(&copied_regions[..region_count], boot_info.hhdm_offset) }
    {
        serial_println!("[ASTRALIS] FATAL: Frame allocator init failed: {:?}", err);
        fatal_halt("Frame allocator init failed");
    }

    // 6. Reserve contiguous kernel heap (64-96 MiB on standard VMs) and register global stats.
    match init_kernel_heap(boot_info.hhdm_offset) {
        Ok((heap_phys, heap_bytes)) => {
            serial_println!(
                "[ASTRALIS] Kernel heap ready: {} MiB at phys={:#018x}",
                heap_bytes / (1024 * 1024),
                heap_phys
            );
        }
        Err(msg) => fatal_halt(msg),
    }

    // 7. Transfer into heap-allocated KernelRuntime (drivers, VFS, A/B confirm, Aero UI, event loop).
    let mut rt = runtime::KernelRuntime::initialize(boot_info);
    rt.run_forever()
}

fn fatal_halt(reason: &str) -> ! {
    serial_println!("[ASTRALIS] FATAL HALT: {}", reason);
    loop {
        cpu::cli();
        cpu::hlt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    cpu::cli();
    serial_println!("\n[ASTRALIS] KERNEL PANIC: {}", info);
    loop {
        cpu::cli();
        cpu::hlt();
    }
}
