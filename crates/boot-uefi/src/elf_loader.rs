//! ELF64 higher-half kernel loader using `astralis_abi::Elf64File`.
//!
//! Allocates physical pages via UEFI `AllocatePages`, copies each `PT_LOAD`
//! segment's `p_filesz` bytes, zeroes `p_memsz - p_filesz` (`.bss`), and
//! records compact virtual-to-physical mapping descriptors that survive
//! `ExitBootServices` with zero heap allocations.

use core::ptr;

use astralis_abi::Elf64File;

use crate::serial_println;
use crate::uefi::{is_error, AllocateType, BootServices, MemoryType};

const PAGE_SIZE: u64 = 4096;
const CONTIGUOUS_SPAN_LIMIT: u64 = 256 * 1024 * 1024; // 256 MiB
pub const MAX_LOAD_SEGMENTS: usize = 32;

/// Recorded permission/range metadata for a single ELF `PT_LOAD` segment.
#[derive(Debug, Clone, Copy)]
pub struct SegmentRecord {
    pub vaddr_start: u64,
    pub vaddr_end: u64,
    /// Only populated in non-contiguous (sparse) mode; in contiguous mode
    /// physical addresses are computed from `LoadedKernel::phys_base`.
    pub sparse_phys_base: u64,
    pub sparse_num_pages: usize,
    pub writable: bool,
    pub executable: bool,
}

impl SegmentRecord {
    pub const fn empty() -> Self {
        Self {
            vaddr_start: 0,
            vaddr_end: 0,
            sparse_phys_base: 0,
            sparse_num_pages: 0,
            writable: false,
            executable: false,
        }
    }
}

/// Physical address span occupied by loaded kernel ELF segments.
#[derive(Debug, Clone, Copy)]
pub struct PhysSpan {
    pub base: u64,
    pub length: u64,
}

impl PhysSpan {
    pub const fn empty() -> Self {
        Self { base: 0, length: 0 }
    }
}

/// Complete, heap-free description of a loaded ELF64 kernel image.
#[derive(Debug, Clone, Copy)]
pub struct LoadedKernel {
    pub entry_point: u64,
    pub min_vaddr_aligned: u64,
    pub max_vaddr_aligned: u64,
    pub contiguous: bool,
    pub kernel_phys_base: u64,
    pub kernel_size: usize,
    pub segments: [SegmentRecord; MAX_LOAD_SEGMENTS],
    pub segment_count: usize,
    pub phys_spans: [PhysSpan; MAX_LOAD_SEGMENTS],
    pub phys_span_count: usize,
}

impl LoadedKernel {
    pub fn phys_spans(&self) -> &[PhysSpan] {
        &self.phys_spans[..self.phys_span_count]
    }

    pub fn segments(&self) -> &[SegmentRecord] {
        &self.segments[..self.segment_count]
    }
}

#[inline]
const fn align_down_4k(addr: u64) -> u64 {
    addr & !(PAGE_SIZE - 1)
}

#[inline]
const fn align_up_4k(addr: u64) -> u64 {
    addr.saturating_add(PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

/// Parses `raw_elf` and loads all `PT_LOAD` segments into newly allocated UEFI physical pages.
pub unsafe fn load_kernel_elf(
    raw_elf: &[u8],
    bs: &BootServices,
) -> Result<LoadedKernel, &'static str> {
    let elf = Elf64File::parse(raw_elf).map_err(|_| "ELF64 header/segment validation failed")?;
    let entry_point = elf.entry_point();
    if entry_point == 0 {
        return Err("ELF64 entry point is null");
    }

    let (min_vaddr, max_vaddr) = elf
        .virtual_bounds()
        .ok_or("ELF64 image contains no non-empty PT_LOAD segments")?;
    let min_vaddr_aligned = align_down_4k(min_vaddr);
    let max_vaddr_aligned = align_up_4k(max_vaddr);
    let virtual_span = max_vaddr_aligned.saturating_sub(min_vaddr_aligned);
    if virtual_span == 0 {
        return Err("ELF64 virtual span is zero");
    }

    serial_println!(
        "[UEFI] ELF64 parsed: entry={:#018x} virt=[{:#018x}..{:#018x}) span={:#x}",
        entry_point,
        min_vaddr_aligned,
        max_vaddr_aligned,
        virtual_span
    );

    let mut segments = [SegmentRecord::empty(); MAX_LOAD_SEGMENTS];
    let mut segment_count = 0usize;
    let mut phys_spans = [PhysSpan::empty(); MAX_LOAD_SEGMENTS];
    let mut phys_span_count = 0usize;

    if virtual_span <= CONTIGUOUS_SPAN_LIMIT {
        // Contiguous allocation path: handles overlapping page boundaries between
        // adjacent PT_LOAD segments seamlessly and yields a single physical span.
        let total_pages = (virtual_span / PAGE_SIZE) as usize;
        let total_bytes = total_pages * (PAGE_SIZE as usize);
        let mut phys_base: u64 = 0;
        let status = (bs.allocate_pages)(
            AllocateType::AllocateAnyPages,
            MemoryType::LoaderData,
            total_pages,
            &mut phys_base,
        );
        if is_error(status) || phys_base == 0 {
            return Err("UEFI AllocatePages failed for kernel ELF image");
        }

        // Zero entire span up front (clears all .bss tails and intra-page padding).
        ptr::write_bytes(phys_base as *mut u8, 0, total_bytes);

        for seg in elf.load_segments() {
            if seg.mem_size == 0 {
                continue;
            }
            if segment_count >= MAX_LOAD_SEGMENTS {
                let _ = (bs.free_pages)(phys_base, total_pages);
                return Err("ELF64 has more than 32 PT_LOAD segments");
            }

            let dst_offset = (seg.vaddr - min_vaddr_aligned) as usize;
            if !seg.data.is_empty() {
                ptr::copy_nonoverlapping(
                    seg.data.as_ptr(),
                    (phys_base as *mut u8).add(dst_offset),
                    seg.data.len(),
                );
            }

            let seg_end = seg
                .vaddr
                .checked_add(seg.mem_size)
                .ok_or("ELF64 segment virtual address overflow")?;

            serial_println!(
                "[UEFI]   PT_LOAD #{}: vaddr={:#018x} filesz={:#x} memsz={:#x} flags={}{}{}",
                segment_count,
                seg.vaddr,
                seg.file_size,
                seg.mem_size,
                if seg.is_readable() { 'R' } else { '-' },
                if seg.is_writable() { 'W' } else { '-' },
                if seg.is_executable() { 'X' } else { '-' },
            );

            segments[segment_count] = SegmentRecord {
                vaddr_start: seg.vaddr,
                vaddr_end: seg_end,
                sparse_phys_base: 0,
                sparse_num_pages: 0,
                writable: seg.is_writable(),
                executable: seg.is_executable(),
            };
            segment_count += 1;
        }

        phys_spans[0] = PhysSpan {
            base: phys_base,
            length: total_bytes as u64,
        };
        phys_span_count = 1;

        serial_println!(
            "[UEFI] Loaded kernel into contiguous physical RAM at {:#018x} ({} pages / {} bytes)",
            phys_base,
            total_pages,
            total_bytes
        );

        Ok(LoadedKernel {
            entry_point,
            min_vaddr_aligned,
            max_vaddr_aligned,
            contiguous: true,
            kernel_phys_base: phys_base,
            kernel_size: total_bytes,
            segments,
            segment_count,
            phys_spans,
            phys_span_count,
        })
    } else {
        // Sparse per-segment allocation fallback for ELF images spanning > 256 MiB virtually.
        let mut first_phys = 0u64;
        let mut total_loaded_bytes = 0usize;

        for seg in elf.load_segments() {
            if seg.mem_size == 0 {
                continue;
            }
            if segment_count >= MAX_LOAD_SEGMENTS {
                return Err("ELF64 has more than 32 PT_LOAD segments");
            }

            let seg_start_aligned = align_down_4k(seg.vaddr);
            let seg_end = seg
                .vaddr
                .checked_add(seg.mem_size)
                .ok_or("ELF64 segment virtual address overflow")?;
            let seg_end_aligned = align_up_4k(seg_end);
            let num_pages = ((seg_end_aligned - seg_start_aligned) / PAGE_SIZE) as usize;
            let alloc_bytes = num_pages * (PAGE_SIZE as usize);

            let mut seg_phys: u64 = 0;
            let status = (bs.allocate_pages)(
                AllocateType::AllocateAnyPages,
                MemoryType::LoaderData,
                num_pages,
                &mut seg_phys,
            );
            if is_error(status) || seg_phys == 0 {
                return Err("UEFI AllocatePages failed for sparse kernel segment");
            }

            ptr::write_bytes(seg_phys as *mut u8, 0, alloc_bytes);
            let page_offset = (seg.vaddr - seg_start_aligned) as usize;
            if !seg.data.is_empty() {
                ptr::copy_nonoverlapping(
                    seg.data.as_ptr(),
                    (seg_phys as *mut u8).add(page_offset),
                    seg.data.len(),
                );
            }

            if first_phys == 0 {
                first_phys = seg_phys;
            }
            total_loaded_bytes = total_loaded_bytes.saturating_add(alloc_bytes);

            segments[segment_count] = SegmentRecord {
                vaddr_start: seg.vaddr,
                vaddr_end: seg_end,
                sparse_phys_base: seg_phys,
                sparse_num_pages: num_pages,
                writable: seg.is_writable(),
                executable: seg.is_executable(),
            };
            phys_spans[phys_span_count] = PhysSpan {
                base: seg_phys,
                length: alloc_bytes as u64,
            };
            segment_count += 1;
            phys_span_count += 1;
        }

        Ok(LoadedKernel {
            entry_point,
            min_vaddr_aligned,
            max_vaddr_aligned,
            contiguous: false,
            kernel_phys_base: first_phys,
            kernel_size: total_loaded_bytes,
            segments,
            segment_count,
            phys_spans,
            phys_span_count,
        })
    }
}
