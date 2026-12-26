//! UEFI Memory Map retrieval, `ExitBootServices` retry loop, and normalization
//! into a sorted, non-overlapping `astralis_abi::MemoryRegion` table.

use alloc::vec;
use core::arch::asm;
use core::ptr;

use astralis_abi::{FramebufferInfo, MemoryKind, MemoryRegion};

use crate::elf_loader::PhysSpan;
use crate::paging::{align_down, align_up, FOUR_GIB, PAGE_SIZE_2M, PAGE_SIZE_4K};
use crate::serial_println;
use crate::uefi::{
    is_error, AllocateType, BootServices, Handle, MemoryDescriptor, MemoryType,
    EFI_BUFFER_TOO_SMALL,
};

/// Upper clamp for automatic HHDM linear mapping (512 GiB).
const MAX_HHDM_RAM_END: u64 = 512 * 1024 * 1024 * 1024;

/// Maximum number of `GetMemoryMap` + `ExitBootServices` retries per UEFI spec.
const MAX_EBS_ATTEMPTS: usize = 32;

/// Raw UEFI memory map snapshot captured immediately prior to `ExitBootServices`.
pub struct RawMemoryMap {
    pub buf_ptr: *const u8,
    pub map_size: usize,
    pub desc_size: usize,
}

/// Translates a UEFI `EFI_MEMORY_TYPE` discriminant into `astralis_abi::MemoryKind`.
#[inline]
pub const fn uefi_type_to_memory_kind(mem_type: u32) -> MemoryKind {
    match mem_type {
        7 => MemoryKind::Usable,                  // EfiConventionalMemory
        1 | 2 | 3 | 4 => MemoryKind::BootloaderReclaimable, // LoaderCode/Data, BootServicesCode/Data
        9 => MemoryKind::AcpiReclaimable,         // EfiACPIReclaimMemory
        10 => MemoryKind::AcpiNvs,                // EfiACPIMemoryNVS
        8 => MemoryKind::BadMemory,               // EfiUnusableMemory
        _ => MemoryKind::Reserved, // Reserved, RuntimeServices, MMIO, PalCode, Persistent
    }
}

/// Returns `true` if `mem_type` corresponds to system RAM (not PCIe MMIO/port space)
/// so `max_phys_end` is not inflated by high 64-bit MMIO BAR addresses.
#[inline]
const fn is_ram_memory_type(mem_type: u32) -> bool {
    matches!(mem_type, 1..=10 | 14)
}

/// Performs an early `GetMemoryMap` probe (while Boot Services & heap are active)
/// to estimate `max(4 GiB, max_ram_end)` before sizing the page-table frame pool.
pub unsafe fn probe_max_ram_end(bs: &BootServices) -> u64 {
    let mut map_size: usize = 0;
    let mut map_key: usize = 0;
    let mut desc_size: usize = 0;
    let mut desc_ver: u32 = 0;

    let _ = (bs.get_memory_map)(
        &mut map_size,
        ptr::null_mut(),
        &mut map_key,
        &mut desc_size,
        &mut desc_ver,
    );
    if map_size == 0 {
        return FOUR_GIB;
    }

    // Add generous padding for descriptors added by our own heap allocation.
    let alloc_size = map_size.saturating_add(desc_size.max(48).saturating_mul(16));
    let mut buf = vec![0u8; alloc_size];
    let mut actual_size = buf.len();

    let status = (bs.get_memory_map)(
        &mut actual_size,
        buf.as_mut_ptr() as *mut MemoryDescriptor,
        &mut map_key,
        &mut desc_size,
        &mut desc_ver,
    );
    if is_error(status) || desc_size < core::mem::size_of::<MemoryDescriptor>() {
        return FOUR_GIB;
    }

    let mut max_end = FOUR_GIB;
    let mut off = 0usize;
    while off.saturating_add(desc_size) <= actual_size {
        let desc = ptr::read_unaligned(buf.as_ptr().add(off) as *const MemoryDescriptor);
        if desc.number_of_pages > 0 && is_ram_memory_type(desc.memory_type) {
            let end = desc
                .physical_start
                .saturating_add(desc.number_of_pages.saturating_mul(PAGE_SIZE_4K));
            if end > max_end && end <= MAX_HHDM_RAM_END {
                max_end = end;
            }
        }
        off += desc_size;
    }

    align_up(max_end, PAGE_SIZE_2M).min(MAX_HHDM_RAM_END)
}

/// Executes the UEFI-spec-compliant `GetMemoryMap` + `ExitBootServices` retry loop.
///
/// The caller MUST have already disabled the pool allocator and dropped all heap
/// allocations before invoking this function. On success, CPU interrupts are
/// disabled (`cli`) before returning.
pub unsafe fn exit_boot_services_with_mmap(
    image_handle: Handle,
    bs: &BootServices,
    mut raw_buf_phys: u64,
    mut raw_buf_bytes: usize,
) -> Result<RawMemoryMap, &'static str> {
    for _attempt in 0..MAX_EBS_ATTEMPTS {
        let mut map_size = raw_buf_bytes;
        let mut map_key: usize = 0;
        let mut desc_size: usize = 0;
        let mut desc_ver: u32 = 0;

        let status = (bs.get_memory_map)(
            &mut map_size,
            raw_buf_phys as *mut MemoryDescriptor,
            &mut map_key,
            &mut desc_size,
            &mut desc_ver,
        );

        if status == EFI_BUFFER_TOO_SMALL {
            // Allocate a larger physical page buffer and retry.
            let needed = map_size.saturating_add(desc_size.max(48).saturating_mul(16));
            let pages = needed.div_ceil(PAGE_SIZE_4K as usize);
            let mut new_phys: u64 = 0;
            let alloc_st = (bs.allocate_pages)(
                AllocateType::AllocateAnyPages,
                MemoryType::LoaderData,
                pages,
                &mut new_phys,
            );
            if is_error(alloc_st) || new_phys == 0 {
                return Err("AllocatePages failed while growing GetMemoryMap buffer");
            }
            raw_buf_phys = new_phys;
            raw_buf_bytes = pages * (PAGE_SIZE_4K as usize);
            continue;
        }

        if is_error(status) {
            return Err("UEFI GetMemoryMap failed");
        }

        let ebs_status = (bs.exit_boot_services)(image_handle, map_key);
        if !is_error(ebs_status) {
            // Disable interrupts immediately after firmware relinquishes control.
            asm!("cli", options(nomem, nostack, preserves_flags));
            return Ok(RawMemoryMap {
                buf_ptr: raw_buf_phys as *const u8,
                map_size,
                desc_size,
            });
        }
        // Per UEFI 2.10 Section 7.4.6, if ExitBootServices returns EFI_INVALID_PARAMETER
        // because the memory map changed between GetMemoryMap and ExitBootServices,
        // loop and retrieve the fresh map key.
    }

    Err("UEFI ExitBootServices failed after maximum retries")
}

/// Inserts an exclusive-priority physical region `[ov_base, ov_base + ov_len)` with
/// `ov_kind`, clipping or splitting any overlapping entries in `regions[..*len]`.
fn apply_overlay(
    regions: &mut [MemoryRegion],
    len: &mut usize,
    ov_base: u64,
    ov_len: u64,
    ov_kind: MemoryKind,
) {
    if ov_len == 0 {
        return;
    }
    let ov_end = ov_base.saturating_add(ov_len);
    if ov_end <= ov_base {
        return;
    }

    let mut i = 0usize;
    while i < *len {
        let r = regions[i];
        let r_start = r.base;
        let r_end = r.end();

        // No overlap
        if r_end <= ov_base || ov_end <= r_start {
            i += 1;
            continue;
        }

        // Completely covered by overlay -> remove entry
        if ov_base <= r_start && r_end <= ov_end {
            *len -= 1;
            regions[i] = regions[*len];
            continue;
        }

        // Split strictly in the middle -> keep left piece, append right piece
        if r_start < ov_base && ov_end < r_end {
            regions[i] = MemoryRegion::new(r_start, ov_base - r_start, r.kind);
            if *len < regions.len() {
                regions[*len] = MemoryRegion::new(ov_end, r_end - ov_end, r.kind);
                *len += 1;
            }
            i += 1;
            continue;
        }

        // Right portion clipped
        if r_start < ov_base {
            regions[i] = MemoryRegion::new(r_start, ov_base - r_start, r.kind);
            i += 1;
            continue;
        }

        // Left portion clipped
        regions[i] = MemoryRegion::new(ov_end, r_end - ov_end, r.kind);
        i += 1;
    }

    if *len < regions.len() {
        regions[*len] = MemoryRegion::new(ov_base, ov_end - ov_base, ov_kind);
        *len += 1;
    }
}

/// Converts the raw UEFI memory map into a sorted, non-overlapping, coalesced
/// `astralis_abi::MemoryRegion` array, returning `(entry_count, max_ram_end)`.
pub unsafe fn build_normalized_memory_map(
    raw: &RawMemoryMap,
    out_regions: &mut [MemoryRegion],
    kernel_spans: &[PhysSpan],
    stack_span: PhysSpan,
    initrd_span: Option<PhysSpan>,
    fb: &FramebufferInfo,
) -> (usize, u64) {
    let mut len = 0usize;
    let mut max_ram_end = FOUR_GIB;

    if raw.desc_size >= core::mem::size_of::<MemoryDescriptor>() {
        let mut off = 0usize;
        while off.saturating_add(raw.desc_size) <= raw.map_size {
            let desc = ptr::read_unaligned(raw.buf_ptr.add(off) as *const MemoryDescriptor);
            off += raw.desc_size;

            if desc.number_of_pages == 0 {
                continue;
            }
            let byte_len = desc.number_of_pages.saturating_mul(PAGE_SIZE_4K);
            let end = desc.physical_start.saturating_add(byte_len);

            if is_ram_memory_type(desc.memory_type) && end > max_ram_end && end <= MAX_HHDM_RAM_END
            {
                max_ram_end = end;
            }

            if len < out_regions.len() {
                out_regions[len] = MemoryRegion::new(
                    desc.physical_start,
                    byte_len,
                    uefi_type_to_memory_kind(desc.memory_type),
                );
                len += 1;
            }
        }
    }

    // Reserve physical frame 0 so physical null pointers are never allocated.
    apply_overlay(out_regions, &mut len, 0, PAGE_SIZE_4K, MemoryKind::Reserved);

    // Tag kernel ELF segments, kernel stack, and initrd as KernelAndModules.
    for span in kernel_spans {
        apply_overlay(
            out_regions,
            &mut len,
            span.base,
            span.length,
            MemoryKind::KernelAndModules,
        );
    }
    apply_overlay(
        out_regions,
        &mut len,
        stack_span.base,
        stack_span.length,
        MemoryKind::KernelAndModules,
    );
    if let Some(initrd) = initrd_span {
        apply_overlay(
            out_regions,
            &mut len,
            initrd.base,
            initrd.length,
            MemoryKind::KernelAndModules,
        );
    }

    // Tag linear framebuffer range as Framebuffer.
    if fb.is_valid() {
        let fb_start = align_down(fb.phys_addr, PAGE_SIZE_4K);
        let fb_end = align_up(fb.phys_addr.saturating_add(fb.size as u64), PAGE_SIZE_4K);
        apply_overlay(
            out_regions,
            &mut len,
            fb_start,
            fb_end.saturating_sub(fb_start),
            MemoryKind::Framebuffer,
        );
    }

    // Insertion-sort by base physical address (zero heap allocations).
    for i in 1..len {
        let key = out_regions[i];
        let mut j = i;
        while j > 0 && out_regions[j - 1].base > key.base {
            out_regions[j] = out_regions[j - 1];
            j -= 1;
        }
        out_regions[j] = key;
    }

    // Coalesce contiguous regions with identical MemoryKind.
    if len > 1 {
        let mut write_idx = 0usize;
        for read_idx in 1..len {
            let prev = out_regions[write_idx];
            let curr = out_regions[read_idx];
            if prev.kind == curr.kind && prev.end() == curr.base {
                out_regions[write_idx].length = prev.length.saturating_add(curr.length);
            } else {
                write_idx += 1;
                out_regions[write_idx] = curr;
            }
        }
        len = write_idx + 1;
    }

    let max_ram_aligned = align_up(max_ram_end, PAGE_SIZE_2M).min(MAX_HHDM_RAM_END);
    serial_println!(
        "[UEFI] Normalized memory map: {} regions, HHDM span=0..{:#x}",
        len,
        max_ram_aligned
    );

    (len, max_ram_aligned)
}
