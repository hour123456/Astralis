//! 4-level x86-64 page table builder for Legacy BIOS Stage 2 kernel handoff.

use astralis_abi::DEFAULT_HHDM_OFFSET;

use crate::memory::{align_down, align_up, PhysBumpAllocator};

pub const PTE_PRESENT: u64 = 1 << 0;
pub const PTE_WRITABLE: u64 = 1 << 1;
pub const PTE_PWT: u64 = 1 << 3;
pub const PTE_PCD: u64 = 1 << 4;
pub const PTE_HUGE_2M: u64 = 1 << 7;
pub const PTE_NO_EXECUTE: u64 = 1 << 63;

const PTE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const PAGE_SIZE_4K: u64 = 0x1000;
const PAGE_SIZE_2M: u64 = 0x20_0000;
const GIB: u64 = 0x4000_0000;
/// Maximum HHDM span supported by a single PML4 entry (512 GiB).
const MAX_HHDM_SPAN: u64 = 512 * GIB;

/// 4-level page table builder operating directly in identity-mapped physical memory.
pub struct PageTableBuilder {
    pml4_phys: u64,
    nx_supported: bool,
}

impl PageTableBuilder {
    /// Allocates a fresh zeroed PML4 table from `alloc`.
    ///
    /// # Safety
    /// Identity mapping must cover all memory returned by `alloc`.
    pub unsafe fn new(alloc: &mut PhysBumpAllocator, nx_supported: bool) -> Option<Self> {
        let pml4_phys = alloc.alloc_zeroed_pages(1)?;
        Some(Self {
            pml4_phys,
            nx_supported,
        })
    }

    /// Returns the physical address of the root PML4 table for `CR3`.
    pub const fn pml4_phys(&self) -> u64 {
        self.pml4_phys
    }

    /// Maps physical `0 .. 4 GiB` identity (`virt == phys`) using 2 MiB pages for
    /// trampoline and GDTR safety across the `CR3` switch.
    ///
    /// # Safety
    /// Identity mapping must cover all page tables allocated from `alloc`.
    pub unsafe fn map_identity_4gib(&mut self, alloc: &mut PhysBumpAllocator) -> Option<()> {
        let flags = PTE_PRESENT | PTE_WRITABLE | PTE_HUGE_2M;
        let mut phys = 0u64;
        while phys < 4 * GIB {
            self.map_2m(alloc, phys, phys, flags)?;
            phys += PAGE_SIZE_2M;
        }
        Some(())
    }

    /// Maps physical `0 .. max(4 GiB, align_up(max_phys_end, 1 GiB))` at
    /// `DEFAULT_HHDM_OFFSET + phys` using 2 MiB huge pages.
    ///
    /// # Safety
    /// Identity mapping must cover all page tables allocated from `alloc`.
    pub unsafe fn map_hhdm(
        &mut self,
        alloc: &mut PhysBumpAllocator,
        max_phys_end: u64,
    ) -> Option<u64> {
        let span = align_up(max_phys_end, GIB).clamp(4 * GIB, MAX_HHDM_SPAN);
        let flags = PTE_PRESENT | PTE_WRITABLE | PTE_HUGE_2M;
        let mut phys = 0u64;
        while phys < span {
            self.map_2m(alloc, DEFAULT_HHDM_OFFSET + phys, phys, flags)?;
            phys += PAGE_SIZE_2M;
        }
        Some(span)
    }

    /// Ensures framebuffer MMIO `[fb_phys, fb_phys + fb_size)` is mapped at
    /// `DEFAULT_HHDM_OFFSET + fb_phys`.
    ///
    /// # Safety
    /// Identity mapping must cover all page tables allocated from `alloc`.
    pub unsafe fn map_framebuffer_mmio(
        &mut self,
        alloc: &mut PhysBumpAllocator,
        fb_phys: u64,
        fb_size: usize,
        already_mapped_hhdm_span: u64,
    ) -> Option<()> {
        if fb_phys == 0 || fb_size == 0 {
            return Some(());
        }
        let fb_end = fb_phys.saturating_add(fb_size as u64);
        if fb_end <= already_mapped_hhdm_span {
            // Already covered by the 0..hhdm_span HHDM mapping.
            return Some(());
        }

        let mut flags = PTE_PRESENT | PTE_WRITABLE | PTE_HUGE_2M | PTE_PWT | PTE_PCD;
        if self.nx_supported {
            flags |= PTE_NO_EXECUTE;
        }

        let mut phys = align_down(fb_phys, PAGE_SIZE_2M);
        let end = align_up(fb_end, PAGE_SIZE_2M);
        while phys < end {
            self.map_2m(alloc, DEFAULT_HHDM_OFFSET.wrapping_add(phys), phys, flags)?;
            phys += PAGE_SIZE_2M;
        }
        Some(())
    }

    /// Maps a single 2 MiB huge page (`vaddr` and `paddr` must be 2 MiB aligned).
    ///
    /// # Safety
    /// Identity mapping must cover all page tables allocated from `alloc`.
    pub unsafe fn map_2m(
        &mut self,
        alloc: &mut PhysBumpAllocator,
        vaddr: u64,
        paddr: u64,
        flags: u64,
    ) -> Option<()> {
        let pml4 = table_mut(self.pml4_phys);
        let pdpt_phys = ensure_next_table(alloc, &mut pml4[pml4_index(vaddr)])?;
        let pdpt = table_mut(pdpt_phys);
        let pd_phys = ensure_next_table(alloc, &mut pdpt[pdpt_index(vaddr)])?;
        let pd = table_mut(pd_phys);

        pd[pd_index(vaddr)] = (paddr & !0x1F_FFFF) | (flags | PTE_PRESENT | PTE_HUGE_2M);
        Some(())
    }

    /// Maps a single 4 KiB page (`vaddr` and `paddr` must be 4 KiB aligned).
    ///
    /// If `vaddr` was already mapped (e.g. two ELF `PT_LOAD` segments sharing a
    /// boundary page), permissions are merged permissively (`W` ORed, `NX` ANDed).
    ///
    /// # Safety
    /// Identity mapping must cover all page tables allocated from `alloc`.
    pub unsafe fn map_4k(
        &mut self,
        alloc: &mut PhysBumpAllocator,
        vaddr: u64,
        paddr: u64,
        writable: bool,
        executable: bool,
    ) -> Option<()> {
        let pml4 = table_mut(self.pml4_phys);
        let pdpt_phys = ensure_next_table(alloc, &mut pml4[pml4_index(vaddr)])?;
        let pdpt = table_mut(pdpt_phys);
        let pd_phys = ensure_next_table(alloc, &mut pdpt[pdpt_index(vaddr)])?;
        let pd = table_mut(pd_phys);

        let pde = &mut pd[pd_index(vaddr)];
        // If an existing 2 MiB huge page covers this PD entry, split it into 512 x 4 KiB entries.
        if (*pde & PTE_PRESENT) != 0 && (*pde & PTE_HUGE_2M) != 0 {
            let huge_base = *pde & !0x1F_FFFF;
            let huge_flags = *pde & !(PTE_ADDR_MASK | PTE_HUGE_2M);
            let pt_phys = alloc.alloc_zeroed_pages(1)?;
            let pt = table_mut(pt_phys);
            for (i, entry) in pt.iter_mut().enumerate() {
                *entry = (huge_base + (i as u64) * PAGE_SIZE_4K) | huge_flags | PTE_PRESENT;
            }
            *pde = pt_phys | PTE_PRESENT | PTE_WRITABLE;
        }

        let pt_phys = ensure_next_table(alloc, pde)?;
        let pt = table_mut(pt_phys);
        let slot = &mut pt[pt_index(vaddr)];

        let mut flags = PTE_PRESENT;
        if writable {
            flags |= PTE_WRITABLE;
        }
        if !executable && self.nx_supported {
            flags |= PTE_NO_EXECUTE;
        }

        if (*slot & PTE_PRESENT) != 0 && (*slot & PTE_ADDR_MASK) == (paddr & PTE_ADDR_MASK) {
            // Merge permissions when two ELF segments share a 4 KiB page.
            let old = *slot;
            let merged_w = (old & PTE_WRITABLE) | (flags & PTE_WRITABLE);
            let merged_nx = (old & PTE_NO_EXECUTE) & (flags & PTE_NO_EXECUTE);
            *slot = (paddr & PTE_ADDR_MASK) | PTE_PRESENT | merged_w | merged_nx;
        } else {
            *slot = (paddr & PTE_ADDR_MASK) | flags;
        }

        Some(())
    }
}

#[inline]
const fn pml4_index(vaddr: u64) -> usize {
    ((vaddr >> 39) & 0x1FF) as usize
}

#[inline]
const fn pdpt_index(vaddr: u64) -> usize {
    ((vaddr >> 30) & 0x1FF) as usize
}

#[inline]
const fn pd_index(vaddr: u64) -> usize {
    ((vaddr >> 21) & 0x1FF) as usize
}

#[inline]
const fn pt_index(vaddr: u64) -> usize {
    ((vaddr >> 12) & 0x1FF) as usize
}

#[inline]
unsafe fn table_mut<'a>(phys: u64) -> &'a mut [u64; 512] {
    &mut *(phys as *mut [u64; 512])
}

#[inline]
unsafe fn ensure_next_table(alloc: &mut PhysBumpAllocator, entry: &mut u64) -> Option<u64> {
    if (*entry & PTE_PRESENT) != 0 {
        Some(*entry & PTE_ADDR_MASK)
    } else {
        let next = alloc.alloc_zeroed_pages(1)?;
        *entry = next | PTE_PRESENT | PTE_WRITABLE;
        Some(next)
    }
}
