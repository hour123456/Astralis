//! Fresh 4-level x86-64 PML4 page table builder using a pre-allocated physical frame pool.
//!
//! Builds the complete kernel address space after `ExitBootServices`:
//! - Temporary identity map of `0..4 GiB` (+ trampoline/image/stack if above 4 GiB) via 2 MiB pages
//! - Higher-Half Direct Map (HHDM) at `0xFFFF_8000_0000_0000` covering `0..max(4 GiB, max_phys_end)` via 2 MiB pages
//! - Framebuffer MMIO mapped at `HHDM + fb_phys` (4 KiB/2 MiB pages with `PWT | NX`, splitting 2 MiB HHDM entries cleanly if needed)
//! - Kernel ELF64 `PT_LOAD` segments mapped at exact `p_vaddr` with per-page `PRESENT | WRITABLE | NO_EXECUTE`
//! - 128 KiB higher-half kernel stack with an unmapped 4 KiB guard page underneath

use core::arch::asm;
use core::ptr;

use astralis_abi::FramebufferInfo;

use crate::elf_loader::LoadedKernel;

pub const PAGE_SIZE_4K: u64 = 4096;
pub const PAGE_SIZE_2M: u64 = 2 * 1024 * 1024;
pub const FOUR_GIB: u64 = 4 * 1024 * 1024 * 1024;

/// Default top of the 128 KiB higher-half kernel stack (separate 1 GiB slot from kernel text at `0xFFFF_FFFF_8000_0000`).
pub const DEFAULT_KERNEL_STACK_TOP: u64 = 0xFFFF_FFFF_C000_0000;

pub const PTE_PRESENT: u64 = 1 << 0;
pub const PTE_WRITABLE: u64 = 1 << 1;
pub const PTE_PWT: u64 = 1 << 3;
pub const PTE_HUGE: u64 = 1 << 7;
pub const PTE_NO_EXECUTE: u64 = 1 << 63;

const PTE_ADDR_MASK_4K: u64 = 0x000F_FFFF_FFFF_F000;
const PTE_ADDR_MASK_2M: u64 = 0x000F_FFFF_FFE0_0000;
const INTERMEDIATE_FLAGS: u64 = PTE_PRESENT | PTE_WRITABLE;

const IA32_EFER_MSR: u32 = 0xC000_0080;
const EFER_NXE_BIT: u64 = 1 << 11;

#[inline]
pub const fn align_down(val: u64, align: u64) -> u64 {
    val & !(align - 1)
}

#[inline]
pub const fn align_up(val: u64, align: u64) -> u64 {
    val.saturating_add(align - 1) & !(align - 1)
}

/// Checks `CPUID.80000001h:EDX[20]` (NX/XD) and ensures `IA32_EFER.NXE` is enabled
/// before any page table containing bit 63 (`PTE_NO_EXECUTE`) is loaded into `CR3`.
pub unsafe fn enable_nx_if_supported() -> bool {
    let max_ext: u32;
    asm!(
        "push rbx",
        "cpuid",
        "pop rbx",
        inout("eax") 0x8000_0000u32 => max_ext,
        out("ecx") _,
        out("edx") _,
        options(nomem, preserves_flags),
    );
    if max_ext < 0x8000_0001 {
        return false;
    }

    let ext_edx: u32;
    asm!(
        "push rbx",
        "cpuid",
        "pop rbx",
        inout("eax") 0x8000_0001u32 => _,
        out("ecx") _,
        out("edx") ext_edx,
        options(nomem, preserves_flags),
    );
    if (ext_edx & (1 << 20)) == 0 {
        return false;
    }

    let lo: u32;
    let hi: u32;
    asm!(
        "rdmsr",
        in("ecx") IA32_EFER_MSR,
        out("eax") lo,
        out("edx") hi,
        options(nomem, nostack, preserves_flags),
    );
    let efer = ((hi as u64) << 32) | (lo as u64);
    if (efer & EFER_NXE_BIT) == 0 {
        let updated = efer | EFER_NXE_BIT;
        asm!(
            "wrmsr",
            in("ecx") IA32_EFER_MSR,
            in("eax") updated as u32,
            in("edx") (updated >> 32) as u32,
            options(nomem, nostack, preserves_flags),
        );
    }

    true
}

/// Pre-allocated contiguous physical bump pool of 4 KiB page-table frames.
pub struct FramePool {
    base_phys: u64,
    total_frames: usize,
    used_frames: usize,
}

impl FramePool {
    pub const fn new(base_phys: u64, total_frames: usize) -> Self {
        Self {
            base_phys,
            total_frames,
            used_frames: 0,
        }
    }

    pub const fn used_frames(&self) -> usize {
        self.used_frames
    }

    pub const fn total_frames(&self) -> usize {
        self.total_frames
    }

    /// Allocates and zeroes a single 4 KiB physical page frame.
    pub unsafe fn alloc_zeroed(&mut self) -> Result<u64, &'static str> {
        if self.used_frames >= self.total_frames {
            return Err("Page table frame pool exhausted");
        }
        let phys = self.base_phys + (self.used_frames as u64) * PAGE_SIZE_4K;
        self.used_frames += 1;
        ptr::write_bytes(phys as *mut u8, 0, PAGE_SIZE_4K as usize);
        Ok(phys)
    }
}

/// 4-level x86-64 page table builder operating directly on UEFI identity-mapped RAM.
pub struct PageTableBuilder {
    pml4_phys: u64,
    pool: FramePool,
    nx_enabled: bool,
}

impl PageTableBuilder {
    pub unsafe fn new(mut pool: FramePool, nx_enabled: bool) -> Result<Self, &'static str> {
        let pml4_phys = pool.alloc_zeroed()?;
        Ok(Self {
            pml4_phys,
            pool,
            nx_enabled,
        })
    }

    pub const fn pml4_phys(&self) -> u64 {
        self.pml4_phys
    }

    pub const fn frames_used(&self) -> usize {
        self.pool.used_frames()
    }

    pub const fn frames_total(&self) -> usize {
        self.pool.total_frames()
    }

    #[inline]
    const fn sanitize_flags(&self, flags: u64) -> u64 {
        if self.nx_enabled {
            flags
        } else {
            flags & !PTE_NO_EXECUTE
        }
    }

    #[inline]
    unsafe fn table_mut(phys: u64) -> &'static mut [u64; 512] {
        &mut *(phys as *mut [u64; 512])
    }

    unsafe fn ensure_child_table(
        &mut self,
        table_phys: u64,
        index: usize,
    ) -> Result<u64, &'static str> {
        let entry = Self::table_mut(table_phys)[index];
        if (entry & PTE_PRESENT) != 0 {
            if (entry & PTE_HUGE) != 0 {
                return Err("Unexpected 1 GiB huge page during page table walk");
            }
            Ok(entry & PTE_ADDR_MASK_4K)
        } else {
            let child = self.pool.alloc_zeroed()?;
            Self::table_mut(table_phys)[index] = child | INTERMEDIATE_FLAGS;
            Ok(child)
        }
    }

    /// Maps a single 2 MiB page (`virt` and `phys` must be 2 MiB-aligned).
    pub unsafe fn map_2m(
        &mut self,
        virt: u64,
        phys: u64,
        flags: u64,
    ) -> Result<(), &'static str> {
        let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
        let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
        let pd_idx = ((virt >> 21) & 0x1FF) as usize;

        let pdpt_phys = self.ensure_child_table(self.pml4_phys, pml4_idx)?;
        let pd_phys = self.ensure_child_table(pdpt_phys, pdpt_idx)?;

        let clean_flags = self.sanitize_flags(flags) | PTE_PRESENT | PTE_HUGE;
        Self::table_mut(pd_phys)[pd_idx] = (phys & PTE_ADDR_MASK_2M) | clean_flags;
        Ok(())
    }

    /// Maps a single 4 KiB page (`virt` and `phys` must be 4 KiB-aligned).
    ///
    /// If the target 2 MiB PDE currently holds a 2 MiB huge page, it is
    /// transparently split into 512 4 KiB PTEs preserving existing attributes
    /// for all sibling pages.
    pub unsafe fn map_4k(
        &mut self,
        virt: u64,
        phys: u64,
        flags: u64,
    ) -> Result<(), &'static str> {
        let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
        let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
        let pd_idx = ((virt >> 21) & 0x1FF) as usize;
        let pt_idx = ((virt >> 12) & 0x1FF) as usize;

        let pdpt_phys = self.ensure_child_table(self.pml4_phys, pml4_idx)?;
        let pd_phys = self.ensure_child_table(pdpt_phys, pdpt_idx)?;

        let pd_entry = Self::table_mut(pd_phys)[pd_idx];
        let pt_phys = if (pd_entry & PTE_PRESENT) == 0 {
            let new_pt = self.pool.alloc_zeroed()?;
            Self::table_mut(pd_phys)[pd_idx] = new_pt | INTERMEDIATE_FLAGS;
            new_pt
        } else if (pd_entry & PTE_HUGE) != 0 {
            // Split 2 MiB huge page into 512 x 4 KiB PTEs.
            let new_pt = self.pool.alloc_zeroed()?;
            let huge_base = pd_entry & PTE_ADDR_MASK_2M;
            let huge_flags = pd_entry & !(PTE_ADDR_MASK_2M | PTE_HUGE);
            let pt_table = Self::table_mut(new_pt);
            for i in 0..512usize {
                pt_table[i] = (huge_base + (i as u64) * PAGE_SIZE_4K) | huge_flags;
            }
            Self::table_mut(pd_phys)[pd_idx] = new_pt | INTERMEDIATE_FLAGS;
            new_pt
        } else {
            pd_entry & PTE_ADDR_MASK_4K
        };

        let clean_flags = self.sanitize_flags(flags) | PTE_PRESENT;
        Self::table_mut(pt_phys)[pt_idx] = (phys & PTE_ADDR_MASK_4K) | clean_flags;
        Ok(())
    }

    /// Identity-maps `[start, end)` aligned outward to 2 MiB boundaries (executable,
    /// writable) so the post-`CR3` trampoline executes without faulting.
    pub unsafe fn identity_map_2m_range(
        &mut self,
        start: u64,
        end: u64,
    ) -> Result<(), &'static str> {
        let aligned_start = align_down(start, PAGE_SIZE_2M);
        let aligned_end = align_up(end, PAGE_SIZE_2M);
        let mut addr = aligned_start;
        while addr < aligned_end {
            self.map_2m(addr, addr, PTE_PRESENT | PTE_WRITABLE)?;
            addr = addr.saturating_add(PAGE_SIZE_2M);
        }
        Ok(())
    }

    /// Maps physical `[phys_start, phys_end)` at `hhdm_offset + phys` using 2 MiB pages.
    pub unsafe fn hhdm_map_2m_range(
        &mut self,
        hhdm_offset: u64,
        phys_start: u64,
        phys_end: u64,
    ) -> Result<(), &'static str> {
        let aligned_start = align_down(phys_start, PAGE_SIZE_2M);
        let aligned_end = align_up(phys_end, PAGE_SIZE_2M);
        let mut phys = aligned_start;
        while phys < aligned_end {
            let virt = hhdm_offset.wrapping_add(phys);
            self.map_2m(virt, phys, PTE_PRESENT | PTE_WRITABLE | PTE_NO_EXECUTE)?;
            phys = phys.saturating_add(PAGE_SIZE_2M);
        }
        Ok(())
    }

    /// Maps linear framebuffer MMIO at `hhdm_offset + fb.phys_addr` with
    /// `PRESENT | WRITABLE | PWT | NO_EXECUTE` (splits existing 2 MiB HHDM pages
    /// when unaligned, and uses 2 MiB pages for aligned 2 MiB interior chunks).
    pub unsafe fn map_framebuffer(
        &mut self,
        hhdm_offset: u64,
        fb: &FramebufferInfo,
    ) -> Result<(), &'static str> {
        if !fb.is_valid() {
            return Ok(());
        }

        let fb_start = align_down(fb.phys_addr, PAGE_SIZE_4K);
        let fb_end = align_up(fb.phys_addr.saturating_add(fb.size as u64), PAGE_SIZE_4K);
        let fb_flags = PTE_PRESENT | PTE_WRITABLE | PTE_PWT | PTE_NO_EXECUTE;

        let mut phys = fb_start;
        while phys < fb_end {
            let virt = hhdm_offset.wrapping_add(phys);
            if (phys & (PAGE_SIZE_2M - 1)) == 0 && phys.saturating_add(PAGE_SIZE_2M) <= fb_end {
                self.map_2m(virt, phys, fb_flags)?;
                phys = phys.saturating_add(PAGE_SIZE_2M);
            } else {
                self.map_4k(virt, phys, fb_flags)?;
                phys = phys.saturating_add(PAGE_SIZE_4K);
            }
        }
        Ok(())
    }

    /// Maps every loaded ELF64 `PT_LOAD` page at its exact `p_vaddr` with
    /// per-page `PRESENT | WRITABLE | NO_EXECUTE` permissions.
    pub unsafe fn map_kernel(&mut self, kernel: &LoadedKernel) -> Result<(), &'static str> {
        if kernel.contiguous {
            let total_pages =
                ((kernel.max_vaddr_aligned - kernel.min_vaddr_aligned) / PAGE_SIZE_4K) as usize;
            let segs = kernel.segments();

            for page_idx in 0..total_pages {
                let page_vaddr = kernel.min_vaddr_aligned + (page_idx as u64) * PAGE_SIZE_4K;
                let page_vend = page_vaddr + PAGE_SIZE_4K;

                let mut covered = false;
                let mut writable = false;
                let mut executable = false;

                for seg in segs {
                    if seg.vaddr_start < page_vend && page_vaddr < seg.vaddr_end {
                        covered = true;
                        writable |= seg.writable;
                        executable |= seg.executable;
                    }
                }

                if !covered {
                    continue;
                }

                let mut flags = PTE_PRESENT;
                if writable {
                    flags |= PTE_WRITABLE;
                }
                if !executable {
                    flags |= PTE_NO_EXECUTE;
                }

                let page_paddr = kernel.kernel_phys_base + (page_idx as u64) * PAGE_SIZE_4K;
                self.map_4k(page_vaddr, page_paddr, flags)?;
            }
        } else {
            for seg in kernel.segments() {
                let base_vaddr = align_down(seg.vaddr_start, PAGE_SIZE_4K);
                let mut flags = PTE_PRESENT;
                if seg.writable {
                    flags |= PTE_WRITABLE;
                }
                if !seg.executable {
                    flags |= PTE_NO_EXECUTE;
                }
                for i in 0..seg.sparse_num_pages {
                    let off = (i as u64) * PAGE_SIZE_4K;
                    self.map_4k(base_vaddr + off, seg.sparse_phys_base + off, flags)?;
                }
            }
        }

        Ok(())
    }

    /// Maps the 128 KiB higher-half kernel stack with an unmapped 4 KiB guard page
    /// below it, returning the 16-byte-aligned stack top virtual address.
    pub unsafe fn map_kernel_stack(
        &mut self,
        stack_phys_base: u64,
        stack_pages: usize,
        kernel: &LoadedKernel,
    ) -> Result<u64, &'static str> {
        let stack_bytes = (stack_pages as u64) * PAGE_SIZE_4K;
        let default_bottom = DEFAULT_KERNEL_STACK_TOP - stack_bytes;
        let default_guard = default_bottom - PAGE_SIZE_4K;

        let overlaps_kernel = default_guard < kernel.max_vaddr_aligned
            && kernel.min_vaddr_aligned < DEFAULT_KERNEL_STACK_TOP;

        let stack_bottom = if !overlaps_kernel {
            default_bottom
        } else {
            // Place stack cleanly above kernel image with a 4 KiB unmapped guard page.
            align_up(kernel.max_vaddr_aligned, PAGE_SIZE_2M).saturating_add(PAGE_SIZE_4K)
        };

        let stack_flags = PTE_PRESENT | PTE_WRITABLE | PTE_NO_EXECUTE;
        for i in 0..stack_pages {
            let off = (i as u64) * PAGE_SIZE_4K;
            self.map_4k(stack_bottom + off, stack_phys_base + off, stack_flags)?;
        }

        Ok(stack_bottom + stack_bytes)
    }
}

/// Computes a generous number of 4 KiB page-table frames to pre-allocate before
/// `ExitBootServices`, scaling automatically with physical RAM size and kernel size.
pub const fn estimate_required_pt_frames(max_ram_end: u64, kernel_size_bytes: usize) -> usize {
    // Each GiB of HHDM (2 MiB pages) needs 1 PD frame (512 entries * 2 MiB = 1 GiB).
    let ram_gib = max_ram_end.div_ceil(1024 * 1024 * 1024) as usize;
    // Each 2 MiB of kernel (4 KiB pages) needs 1 PT frame.
    let kernel_pt_frames = (kernel_size_bytes / (2 * 1024 * 1024)) + 16;
    // PML4 + identity (5) + HHDM PDPTs + HHDM PDs + FB split slack (64) + kernel + stack + margin.
    let estimated = 128 + ram_gib + (ram_gib / 512) + kernel_pt_frames;
    if estimated < 256 {
        256
    } else {
        estimated
    }
}
