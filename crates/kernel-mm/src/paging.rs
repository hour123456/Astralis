//! 4-Level x86-64 Virtual Memory / Page Table Manager (`PageTableMapper`), HHDM helpers,
//! PAT Write-Combining (WC) framebuffer mapping, MMIO Uncacheable mapping, and per-process
//! user address space creation.
//!
//! PAT encoding matches `kernel-arch`'s `IA32_PAT` MSR (`0x277`) configuration:
//! `[PA0=WB(0x06), PA1=WC(0x01), PA2=UC-(0x07), PA3=UC(0x00), PA4=WC(0x01), PA5=WT(0x04), PA6=WP(0x05), PA7=UC(0x00)]`.
//! Primary framebuffer Write-Combining uses `PAT_INDEX_WC = 1` (`PWT = 1 << 3`, `PCD = 0`, `PAT = 0`),
//! which is identical across both 4 KiB PTEs and 2 MiB PDEs; MMIO uses `PAT_INDEX_UC = 3` (`PCD | PWT`).

use core::fmt;
use core::ops::{BitAnd, BitOr, BitOrAssign, Not};
use core::sync::atomic::{AtomicU64, Ordering};

use astralis_abi::{SpinLock, DEFAULT_HHDM_OFFSET, KERNEL_VIRT_BASE};

use crate::frame::{
    align_down, align_up, FrameSource, HUGE_PAGE_SIZE, HUGE_PAGE_SIZE_U64, PAGE_SIZE, PAGE_SIZE_U64,
};

/// Number of entries in each x86-64 page table level (PML4, PDPT, PD, PT).
pub const ENTRIES_PER_TABLE: usize = 512;

/// First PML4 index belonging to the higher-half kernel address space (`0xFFFF_8000_0000_0000`).
pub const KERNEL_PML4_START_INDEX: usize = 256;

/// Physical address bitmask for 4 KiB PTEs and intermediate table pointers (bits 51..12).
pub const PHYS_ADDR_MASK_4K: u64 = 0x000F_FFFF_FFFF_F000;
/// Physical address bitmask for 2 MiB PDE huge pages (bits 51..21).
pub const PHYS_ADDR_MASK_2M: u64 = 0x000F_FFFF_FFE0_0000;
/// Physical address bitmask for 1 GiB PDPTE huge pages (bits 51..30).
pub const PHYS_ADDR_MASK_1G: u64 = 0x000F_FFFF_C000_0000;

// PAT indices synchronized directly with `kernel_arch::cpu::ASTRALIS_PAT_ENTRIES`.
/// PAT index 0 (`PAT=0, PCD=0, PWT=0`): Write-Back (`WB = 0x06`), default RAM caching.
pub const PAT_INDEX_WB: u8 = 0;
/// PAT index 1 (`PAT=0, PCD=0, PWT=1`): Write-Combining (`WC = 0x01`), primary GPU VRAM mode.
pub const PAT_INDEX_WC: u8 = kernel_arch::cpu::PAT_INDEX_WC;
/// PAT index 2 (`PAT=0, PCD=1, PWT=0`): Uncacheable Minus (`UC- = 0x07`).
pub const PAT_INDEX_UC_MINUS: u8 = 2;
/// PAT index 3 (`PAT=0, PCD=1, PWT=1`): Strongly Uncacheable (`UC = 0x00`), hardware MMIO.
pub const PAT_INDEX_UC: u8 = 3;
/// PAT index 4 (`PAT=1, PCD=0, PWT=0`): Alternate Write-Combining (`WC = 0x01`).
pub const PAT_INDEX_WC_ALT: u8 = kernel_arch::cpu::PAT_INDEX_WC_ALT;
/// PAT index 5 (`PAT=1, PCD=0, PWT=1`): Write-Through (`WT = 0x04`).
pub const PAT_INDEX_WT: u8 = 5;
/// PAT index 6 (`PAT=1, PCD=1, PWT=0`): Write-Protected (`WP = 0x05`).
pub const PAT_INDEX_WP: u8 = 6;

// Compile-time contract verification against `kernel-arch`'s `IA32_PAT` table.
const _: () = {
    assert!(kernel_arch::cpu::ASTRALIS_PAT_ENTRIES[PAT_INDEX_WB as usize] == kernel_arch::cpu::PAT_TYPE_WB);
    assert!(kernel_arch::cpu::ASTRALIS_PAT_ENTRIES[PAT_INDEX_WC as usize] == kernel_arch::cpu::PAT_TYPE_WC);
    assert!(kernel_arch::cpu::ASTRALIS_PAT_ENTRIES[PAT_INDEX_UC as usize] == kernel_arch::cpu::PAT_TYPE_UC);
    assert!(kernel_arch::cpu::ASTRALIS_PAT_ENTRIES[PAT_INDEX_WC_ALT as usize] == kernel_arch::cpu::PAT_TYPE_WC);
    assert!(PageFlags::FRAMEBUFFER_WC.decode_pat_index(false) == PAT_INDEX_WC);
    assert!(PageFlags::FRAMEBUFFER_WC_2M.decode_pat_index(true) == PAT_INDEX_WC);
    assert!(PageFlags::MMIO_UC.decode_pat_index(false) == PAT_INDEX_UC);
};

/// Mapped page granularity returned by [`PageTableMapper::translate_virt_detailed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSize {
    Size4KiB,
    Size2MiB,
    Size1GiB,
}

impl PageSize {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Size4KiB => PAGE_SIZE_U64,
            Self::Size2MiB => HUGE_PAGE_SIZE_U64,
            Self::Size1GiB => 1024 * 1024 * 1024,
        }
    }
}

/// Result of a detailed 4-level page-table translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Translation {
    /// Resolved physical byte address (including intra-page offset).
    pub phys_addr: u64,
    /// Raw leaf page-table entry flags.
    pub flags: PageFlags,
    /// Leaf page size (`4 KiB`, `2 MiB`, or `1 GiB`).
    pub page_size: PageSize,
    /// Decoded 3-bit x86-64 PAT index (`0..=7`) for the leaf entry.
    pub pat_index: u8,
}

/// Errors produced by page table mapping/unmapping operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// Virtual or physical address is not aligned to the requested page size.
    UnalignedAddress,
    /// Virtual address is not a canonical x86-64 48-bit address.
    NonCanonicalAddress,
    /// Target page is already mapped (for non-overwriting map methods).
    AlreadyMapped,
    /// Target page is not currently mapped.
    NotMapped,
    /// Frame allocator failed to supply a page-table frame.
    OutOfMemory,
    /// Operation encountered an incompatible huge-page mapping (e.g., 1 GiB page or unmapping 4K inside 2M).
    HugePageConflict,
    /// Zero-length or overflowing range supplied.
    InvalidRange,
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnalignedAddress => write!(f, "virtual or physical address is not page-aligned"),
            Self::NonCanonicalAddress => write!(f, "virtual address is non-canonical for x86-64"),
            Self::AlreadyMapped => write!(f, "virtual page is already mapped"),
            Self::NotMapped => write!(f, "virtual page is not mapped"),
            Self::OutOfMemory => write!(f, "out of physical frames for page table allocation"),
            Self::HugePageConflict => write!(f, "operation conflicts with an existing huge page"),
            Self::InvalidRange => write!(f, "mapping length is zero or overflows address space"),
        }
    }
}

/// Type-safe bitflags wrapper for x86-64 4-level page table entries.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageFlags(u64);

impl PageFlags {
    pub const EMPTY: Self = Self(0);
    pub const PRESENT: Self = Self(1 << 0);
    pub const WRITABLE: Self = Self(1 << 1);
    pub const USER_ACCESSIBLE: Self = Self(1 << 2);
    pub const WRITE_THROUGH: Self = Self(1 << 3); // PWT
    pub const NO_CACHE: Self = Self(1 << 4); // PCD
    pub const ACCESSED: Self = Self(1 << 5);
    pub const DIRTY: Self = Self(1 << 6);
    /// Huge page bit (`PS`) in PD (2 MiB) and PDPT (1 GiB) entries.
    pub const HUGE_PAGE: Self = Self(1 << 7);
    /// PAT selector bit in 4 KiB leaf PTEs (bit 7).
    pub const PAT_4K: Self = Self(1 << 7);
    pub const GLOBAL: Self = Self(1 << 8);
    /// PAT selector bit in 2 MiB PDE / 1 GiB PDPTE huge-page leaf entries (bit 12).
    pub const PAT_HUGE: Self = Self(1 << 12);
    pub const NO_EXECUTE: Self = Self(1 << 63);

    /// Standard kernel read/write data mapping (WB, non-executable).
    pub const KERNEL_DATA: Self = Self(Self::PRESENT.0 | Self::WRITABLE.0 | Self::NO_EXECUTE.0);
    /// Standard kernel read/execute code mapping (WB, read-only).
    pub const KERNEL_CODE: Self = Self(Self::PRESENT.0);
    /// Standard kernel read-only data mapping (WB, non-executable).
    pub const KERNEL_RODATA: Self = Self(Self::PRESENT.0 | Self::NO_EXECUTE.0);
    /// Standard user-mode read/write data mapping (WB, Ring 3, non-executable).
    pub const USER_DATA: Self =
        Self(Self::PRESENT.0 | Self::WRITABLE.0 | Self::USER_ACCESSIBLE.0 | Self::NO_EXECUTE.0);
    /// Standard user-mode read/execute code mapping (WB, Ring 3, read-only).
    pub const USER_CODE: Self = Self(Self::PRESENT.0 | Self::USER_ACCESSIBLE.0);
    /// Uncacheable hardware MMIO mapping (`PAT_INDEX_UC = 3`: `PCD | PWT | NO_EXECUTE`).
    pub const MMIO_UC: Self = Self(
        Self::PRESENT.0
            | Self::WRITABLE.0
            | Self::NO_CACHE.0
            | Self::WRITE_THROUGH.0
            | Self::NO_EXECUTE.0,
    );
    /// PAT Write-Combining framebuffer mapping (`PAT_INDEX_WC = 1`: `PWT | NO_EXECUTE`),
    /// uniform across both 4 KiB PTEs and 2 MiB huge PDEs and synchronized with `kernel-arch`.
    pub const FRAMEBUFFER_WC: Self =
        Self(Self::PRESENT.0 | Self::WRITABLE.0 | Self::WRITE_THROUGH.0 | Self::NO_EXECUTE.0);
    /// PAT Write-Combining 2 MiB huge-page framebuffer mapping (`PAT_INDEX_WC = 1` + `HUGE_PAGE`).
    pub const FRAMEBUFFER_WC_2M: Self = Self(Self::FRAMEBUFFER_WC.0 | Self::HUGE_PAGE.0);

    /// Wraps raw entry flag bits.
    #[inline]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Returns the raw `u64` flag bitmask.
    #[inline]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Builds the PAT selector bits (`PWT`, `PCD`, and `PAT_4K`/`PAT_HUGE`) for `pat_index` (`0..=7`).
    #[inline]
    pub const fn from_pat_index(pat_index: u8, is_huge: bool) -> Self {
        let mut bits = 0u64;
        if (pat_index & 0b001) != 0 {
            bits |= Self::WRITE_THROUGH.0;
        }
        if (pat_index & 0b010) != 0 {
            bits |= Self::NO_CACHE.0;
        }
        if (pat_index & 0b100) != 0 {
            bits |= if is_huge {
                Self::PAT_HUGE.0
            } else {
                Self::PAT_4K.0
            };
        }
        Self(bits)
    }

    /// Decodes the 3-bit x86-64 PAT index (`0..=7`) from a leaf page-table entry.
    #[inline]
    pub const fn decode_pat_index(self, is_huge: bool) -> u8 {
        let pwt = ((self.0 & Self::WRITE_THROUGH.0) != 0) as u8;
        let pcd = ((self.0 & Self::NO_CACHE.0) != 0) as u8;
        let pat_bit = if is_huge {
            Self::PAT_HUGE.0
        } else {
            Self::PAT_4K.0
        };
        let pat = ((self.0 & pat_bit) != 0) as u8;
        (pat << 2) | (pcd << 1) | pwt
    }
}

impl BitOr for PageFlags {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for PageFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for PageFlags {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl Not for PageFlags {
    type Output = Self;
    #[inline]
    fn not(self) -> Self::Output {
        Self(!self.0)
    }
}

/// Aligned 4 KiB x86-64 hardware page table (512 × 64-bit entries).
#[repr(C, align(4096))]
pub struct PageTable {
    pub entries: [u64; ENTRIES_PER_TABLE],
}

impl PageTable {
    /// Zeroes all 512 entries.
    #[inline]
    pub fn zero(&mut self) {
        self.entries.fill(0);
    }
}

/// Checks whether `vaddr` is a canonical 48-bit x86-64 virtual address.
#[inline]
pub const fn is_canonical(vaddr: u64) -> bool {
    let top = vaddr >> 47;
    top == 0 || top == 0x1_FFFF
}

/// Extracts the 9-bit page table indices `(pml4, pdpt, pd, pt)` for `vaddr`.
#[inline]
pub const fn page_indices(vaddr: u64) -> (usize, usize, usize, usize) {
    let pml4 = ((vaddr >> 39) & 0x1FF) as usize;
    let pdpt = ((vaddr >> 30) & 0x1FF) as usize;
    let pd = ((vaddr >> 21) & 0x1FF) as usize;
    let pt = ((vaddr >> 12) & 0x1FF) as usize;
    (pml4, pdpt, pd, pt)
}

// ============================================================================
// Global HHDM Offset & Address Translation Helpers
// ============================================================================

static GLOBAL_HHDM_OFFSET: AtomicU64 = AtomicU64::new(DEFAULT_HHDM_OFFSET);

/// Initializes the global Higher-Half Direct Map (HHDM) virtual offset
/// (typically `0xFFFF_8000_0000_0000` from `BootInfo.hhdm_offset`).
#[inline]
pub fn init_hhdm(offset: u64) {
    GLOBAL_HHDM_OFFSET.store(offset, Ordering::Release);
}

/// Returns the active global HHDM offset.
#[inline]
pub fn hhdm_offset() -> u64 {
    GLOBAL_HHDM_OFFSET.load(Ordering::Acquire)
}

/// Converts a physical address to its HHDM virtual address (`hhdm_offset() + phys`).
#[inline]
pub fn phys_to_virt(phys: u64) -> u64 {
    hhdm_offset().wrapping_add(phys)
}

/// Converts a physical address to a typed HHDM virtual pointer.
#[inline]
pub fn phys_to_virt_ptr<T>(phys: u64) -> *mut T {
    phys_to_virt(phys) as *mut T
}

/// Converts an HHDM direct-mapped virtual address back to its physical address.
///
/// Returns `None` if `virt` falls outside the HHDM direct-map window.
#[inline]
pub fn hhdm_virt_to_phys(virt: u64) -> Option<u64> {
    let hhdm = hhdm_offset();
    if virt < hhdm {
        return None;
    }
    // When using the standard higher-half direct map, addresses at or above `KERNEL_VIRT_BASE`
    // belong to the kernel ELF image rather than the direct map.
    if hhdm < KERNEL_VIRT_BASE && virt >= KERNEL_VIRT_BASE {
        return None;
    }
    Some(virt - hhdm)
}

/// Converts a virtual address to its physical address.
///
/// Uses the O(1) HHDM direct-map fast path for HHDM addresses, and falls back to walking
/// the global [`KERNEL_PAGE_TABLE`] (when initialized) for kernel ELF or lower-half mappings.
pub fn virt_to_phys(virt: u64) -> Option<u64> {
    if let Some(phys) = hhdm_virt_to_phys(virt) {
        return Some(phys);
    }
    let guard = KERNEL_PAGE_TABLE.lock();
    guard.as_ref().and_then(|mapper| mapper.translate_virt(virt))
}

// ============================================================================
// 4-Level x86-64 Page Table Manager
// ============================================================================

/// 4-level x86-64 page table manager (`PML4 -> PDPT -> PD -> PT`).
///
/// Supports 4 KiB pages, 2 MiB huge pages (including automatic 2 MiB -> 4 KiB splitting when
/// remapping MMIO or partial framebuffer ranges), PAT Write-Combining GPU VRAM mappings,
/// Uncacheable MMIO mappings, and per-process PML4 address space creation.
pub struct PageTableMapper {
    pml4_phys: u64,
    /// Logical virtual HHDM base used for `map_mmio` / `map_framebuffer_wc` target addresses.
    hhdm_offset: u64,
    /// Pointer offset added to physical page-table addresses when dereferencing tables.
    /// Identical to `hhdm_offset` on bare metal; points to a host RAM buffer in unit tests.
    table_access_offset: u64,
    /// Whether page modifications should issue hardware `invlpg` TLB invalidations.
    flush_tlb: bool,
}

impl PageTableMapper {
    /// Creates a `PageTableMapper` for a bare-metal PML4 table accessible via `hhdm_offset`.
    ///
    /// # Safety
    /// - `pml4_phys` must be a valid 4 KiB-aligned physical address of a PML4 page table.
    /// - All existing and newly allocated page-table frames must be readable and writable at
    ///   `hhdm_offset + phys`.
    pub const unsafe fn new(pml4_phys: u64, hhdm_offset: u64) -> Self {
        Self {
            pml4_phys: pml4_phys & PHYS_ADDR_MASK_4K,
            hhdm_offset,
            table_access_offset: hhdm_offset,
            flush_tlb: true,
        }
    }

    /// Creates a `PageTableMapper` backed by a simulated physical RAM buffer (e.g. for host unit
    /// tests) while preserving a realistic logical `hhdm_offset` such as `0xFFFF_8000_0000_0000`.
    ///
    /// # Safety
    /// Every page-table physical address `p` referenced by `pml4_phys` or allocated by callers
    /// must be valid aligned readable/writable memory at `table_access_offset.wrapping_add(p)`.
    pub const unsafe fn new_simulated(
        pml4_phys: u64,
        hhdm_offset: u64,
        table_access_offset: u64,
    ) -> Self {
        Self {
            pml4_phys: pml4_phys & PHYS_ADDR_MASK_4K,
            hhdm_offset,
            table_access_offset,
            flush_tlb: false,
        }
    }

    /// Returns the physical address of the root PML4 page table (suitable for `CR3`).
    #[inline]
    pub const fn pml4_phys(&self) -> u64 {
        self.pml4_phys
    }

    /// Returns the logical HHDM virtual offset configured on this mapper.
    #[inline]
    pub const fn hhdm_offset(&self) -> u64 {
        self.hhdm_offset
    }

    /// Enables or disables hardware `invlpg` flushes on page updates (e.g. disabled for inactive
    /// user address spaces and enabled once loaded into `CR3`).
    #[inline]
    pub fn set_flush_tlb(&mut self, enable: bool) {
        self.flush_tlb = enable;
    }

    #[inline]
    unsafe fn table_ref(&self, phys: u64) -> &PageTable {
        &*(self.table_access_offset.wrapping_add(phys & PHYS_ADDR_MASK_4K) as *const PageTable)
    }

    #[inline]
    unsafe fn table_mut(&mut self, phys: u64) -> &mut PageTable {
        &mut *(self.table_access_offset.wrapping_add(phys & PHYS_ADDR_MASK_4K) as *mut PageTable)
    }

    #[inline]
    fn maybe_invlpg(&self, vaddr: u64) {
        if self.flush_tlb {
            invlpg(vaddr);
        }
    }

    /// Translates virtual address `vaddr` to its mapped physical byte address, handling
    /// 4 KiB, 2 MiB, and 1 GiB leaf pages.
    pub fn translate_virt(&self, vaddr: u64) -> Option<u64> {
        self.translate_virt_detailed(vaddr).map(|t| t.phys_addr)
    }

    /// Translates `vaddr` and returns full physical address, leaf [`PageFlags`], [`PageSize`],
    /// and decoded PAT index (`0..=7`).
    pub fn translate_virt_detailed(&self, vaddr: u64) -> Option<Translation> {
        if !is_canonical(vaddr) {
            return None;
        }
        let (pml4_idx, pdpt_idx, pd_idx, pt_idx) = page_indices(vaddr);

        // Safety: all present entries point to valid 4 KiB-aligned page tables within `table_access_offset`.
        unsafe {
            let pml4e = self.table_ref(self.pml4_phys).entries[pml4_idx];
            if (pml4e & PageFlags::PRESENT.bits()) == 0 {
                return None;
            }

            let pdpte = self.table_ref(pml4e).entries[pdpt_idx];
            if (pdpte & PageFlags::PRESENT.bits()) == 0 {
                return None;
            }
            if (pdpte & PageFlags::HUGE_PAGE.bits()) != 0 {
                let base = pdpte & PHYS_ADDR_MASK_1G;
                let off = vaddr & 0x3FFF_FFFF;
                let flags = PageFlags::from_bits(pdpte & !PHYS_ADDR_MASK_1G);
                return Some(Translation {
                    phys_addr: base + off,
                    flags,
                    page_size: PageSize::Size1GiB,
                    pat_index: flags.decode_pat_index(true),
                });
            }

            let pde = self.table_ref(pdpte).entries[pd_idx];
            if (pde & PageFlags::PRESENT.bits()) == 0 {
                return None;
            }
            if (pde & PageFlags::HUGE_PAGE.bits()) != 0 {
                let base = pde & PHYS_ADDR_MASK_2M;
                let off = vaddr & 0x1F_FFFF;
                let flags = PageFlags::from_bits(pde & !PHYS_ADDR_MASK_2M);
                return Some(Translation {
                    phys_addr: base + off,
                    flags,
                    page_size: PageSize::Size2MiB,
                    pat_index: flags.decode_pat_index(true),
                });
            }

            let pte = self.table_ref(pde).entries[pt_idx];
            if (pte & PageFlags::PRESENT.bits()) == 0 {
                return None;
            }
            let base = pte & PHYS_ADDR_MASK_4K;
            let off = vaddr & 0xFFF;
            let flags = PageFlags::from_bits(pte & !PHYS_ADDR_MASK_4K);
            Some(Translation {
                phys_addr: base + off,
                flags,
                page_size: PageSize::Size4KiB,
                pat_index: flags.decode_pat_index(false),
            })
        }
    }

    /// Maps a single 4 KiB page (`virt -> phys`) with `flags`.
    ///
    /// Returns [`MapError::AlreadyMapped`] if `virt` is already mapped (use [`Self::map_4k_or_replace`]
    /// to split 2 MiB huge pages or overwrite existing mappings).
    pub fn map_4k(
        &mut self,
        virt: u64,
        phys: u64,
        flags: PageFlags,
        frames: &mut impl FrameSource,
    ) -> Result<(), MapError> {
        self.map_4k_inner(virt, phys, flags, frames, false)
    }

    /// Maps or replaces a single 4 KiB page (`virt -> phys`) with `flags`.
    ///
    /// If `virt` currently lies inside a 2 MiB huge page (such as the bootloader's HHDM direct
    /// map), automatically splits that 2 MiB page into 512 × 4 KiB PTEs preserving all sibling
    /// mappings before applying the new entry.
    pub fn map_4k_or_replace(
        &mut self,
        virt: u64,
        phys: u64,
        flags: PageFlags,
        frames: &mut impl FrameSource,
    ) -> Result<(), MapError> {
        self.map_4k_inner(virt, phys, flags, frames, true)
    }

    fn map_4k_inner(
        &mut self,
        virt: u64,
        phys: u64,
        flags: PageFlags,
        frames: &mut impl FrameSource,
        allow_replace_and_split: bool,
    ) -> Result<(), MapError> {
        if !is_canonical(virt) {
            return Err(MapError::NonCanonicalAddress);
        }
        if (virt & (PAGE_SIZE_U64 - 1)) != 0 || (phys & (PAGE_SIZE_U64 - 1)) != 0 {
            return Err(MapError::UnalignedAddress);
        }

        let (pml4_idx, pdpt_idx, pd_idx, pt_idx) = page_indices(virt);
        let user_bit = if flags.contains(PageFlags::USER_ACCESSIBLE) {
            PageFlags::USER_ACCESSIBLE.bits()
        } else {
            0
        };
        let parent_flags = PageFlags::PRESENT.bits() | PageFlags::WRITABLE.bits() | user_bit;

        let pdpt_phys = self.ensure_next_table(self.pml4_phys, pml4_idx, parent_flags, frames)?;
        let pd_phys = self.ensure_next_table(pdpt_phys, pdpt_idx, parent_flags, frames)?;

        // Check if PD entry is currently a 2 MiB huge page.
        let pde = unsafe { self.table_ref(pd_phys).entries[pd_idx] };
        let pt_phys = if (pde & PageFlags::PRESENT.bits()) != 0
            && (pde & PageFlags::HUGE_PAGE.bits()) != 0
        {
            if !allow_replace_and_split {
                return Err(MapError::HugePageConflict);
            }
            self.split_2m_entry(pd_phys, pd_idx, virt, user_bit, frames)?
        } else {
            self.ensure_next_table(pd_phys, pd_idx, parent_flags, frames)?
        };

        let leaf_flags = (flags.bits() | PageFlags::PRESENT.bits()) & !PHYS_ADDR_MASK_4K;
        unsafe {
            let pt = self.table_mut(pt_phys);
            if !allow_replace_and_split && (pt.entries[pt_idx] & PageFlags::PRESENT.bits()) != 0 {
                return Err(MapError::AlreadyMapped);
            }
            pt.entries[pt_idx] = (phys & PHYS_ADDR_MASK_4K) | leaf_flags;
        }
        self.maybe_invlpg(virt);
        Ok(())
    }

    /// Maps a single 2 MiB huge page (`virt -> phys`) with `flags` (`HUGE_PAGE` set automatically).
    ///
    /// Returns [`MapError::AlreadyMapped`] if the PD entry is already present.
    pub fn map_2m(
        &mut self,
        virt: u64,
        phys: u64,
        flags: PageFlags,
        frames: &mut impl FrameSource,
    ) -> Result<(), MapError> {
        self.map_2m_inner(virt, phys, flags, frames, false)
    }

    /// Maps or replaces a 2 MiB huge page (`virt -> phys`) with `flags`.
    ///
    /// If the PD entry currently points to a 4 KiB page table, returns [`MapError::HugePageConflict`]
    /// rather than leaking the existing PT frame; if it is unmapped or already a 2 MiB huge page,
    /// updates the PDE cleanly in place.
    pub fn map_2m_or_replace(
        &mut self,
        virt: u64,
        phys: u64,
        flags: PageFlags,
        frames: &mut impl FrameSource,
    ) -> Result<(), MapError> {
        self.map_2m_inner(virt, phys, flags, frames, true)
    }

    fn map_2m_inner(
        &mut self,
        virt: u64,
        phys: u64,
        flags: PageFlags,
        frames: &mut impl FrameSource,
        allow_replace: bool,
    ) -> Result<(), MapError> {
        if !is_canonical(virt) {
            return Err(MapError::NonCanonicalAddress);
        }
        if (virt & (HUGE_PAGE_SIZE_U64 - 1)) != 0 || (phys & (HUGE_PAGE_SIZE_U64 - 1)) != 0 {
            return Err(MapError::UnalignedAddress);
        }

        let (pml4_idx, pdpt_idx, pd_idx, _) = page_indices(virt);
        let user_bit = if flags.contains(PageFlags::USER_ACCESSIBLE) {
            PageFlags::USER_ACCESSIBLE.bits()
        } else {
            0
        };
        let parent_flags = PageFlags::PRESENT.bits() | PageFlags::WRITABLE.bits() | user_bit;

        let pdpt_phys = self.ensure_next_table(self.pml4_phys, pml4_idx, parent_flags, frames)?;
        let pd_phys = self.ensure_next_table(pdpt_phys, pdpt_idx, parent_flags, frames)?;

        // Clear physical address bits (51..21) and architectural reserved bits (20..13) on 2 MiB PDE.
        const RESERVED_2M_BITS: u64 = 0x001F_E000;
        let leaf_flags =
            (flags.bits() | PageFlags::PRESENT.bits() | PageFlags::HUGE_PAGE.bits())
                & !PHYS_ADDR_MASK_2M
                & !RESERVED_2M_BITS;

        unsafe {
            let pd = self.table_mut(pd_phys);
            let existing = pd.entries[pd_idx];
            if (existing & PageFlags::PRESENT.bits()) != 0 {
                if !allow_replace {
                    return Err(MapError::AlreadyMapped);
                }
                if (existing & PageFlags::HUGE_PAGE.bits()) == 0 {
                    // Existing PDE points to a 4 KiB PT; do not silently leak it.
                    return Err(MapError::HugePageConflict);
                }
            }
            pd.entries[pd_idx] = (phys & PHYS_ADDR_MASK_2M) | leaf_flags;
        }
        self.maybe_invlpg(virt);
        Ok(())
    }

    /// Unmaps a 4 KiB page at `virt`, returning its previously mapped physical frame address.
    pub fn unmap_4k(&mut self, virt: u64) -> Result<u64, MapError> {
        if !is_canonical(virt) {
            return Err(MapError::NonCanonicalAddress);
        }
        if (virt & (PAGE_SIZE_U64 - 1)) != 0 {
            return Err(MapError::UnalignedAddress);
        }
        let (pml4_idx, pdpt_idx, pd_idx, pt_idx) = page_indices(virt);

        unsafe {
            let pml4e = self.table_ref(self.pml4_phys).entries[pml4_idx];
            if (pml4e & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            let pdpte = self.table_ref(pml4e).entries[pdpt_idx];
            if (pdpte & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            if (pdpte & PageFlags::HUGE_PAGE.bits()) != 0 {
                return Err(MapError::HugePageConflict);
            }
            let pde = self.table_ref(pdpte).entries[pd_idx];
            if (pde & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            if (pde & PageFlags::HUGE_PAGE.bits()) != 0 {
                return Err(MapError::HugePageConflict);
            }
            let pt = self.table_mut(pde);
            let pte = pt.entries[pt_idx];
            if (pte & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            pt.entries[pt_idx] = 0;
            self.maybe_invlpg(virt);
            Ok(pte & PHYS_ADDR_MASK_4K)
        }
    }

    /// Unmaps a 2 MiB huge page at `virt`, returning its previously mapped physical base address.
    pub fn unmap_2m(&mut self, virt: u64) -> Result<u64, MapError> {
        if !is_canonical(virt) {
            return Err(MapError::NonCanonicalAddress);
        }
        if (virt & (HUGE_PAGE_SIZE_U64 - 1)) != 0 {
            return Err(MapError::UnalignedAddress);
        }
        let (pml4_idx, pdpt_idx, pd_idx, _) = page_indices(virt);

        unsafe {
            let pml4e = self.table_ref(self.pml4_phys).entries[pml4_idx];
            if (pml4e & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            let pdpte = self.table_ref(pml4e).entries[pdpt_idx];
            if (pdpte & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            if (pdpte & PageFlags::HUGE_PAGE.bits()) != 0 {
                return Err(MapError::HugePageConflict);
            }
            let pd = self.table_mut(pdpte);
            let pde = pd.entries[pd_idx];
            if (pde & PageFlags::PRESENT.bits()) == 0 {
                return Err(MapError::NotMapped);
            }
            if (pde & PageFlags::HUGE_PAGE.bits()) == 0 {
                return Err(MapError::HugePageConflict);
            }
            pd.entries[pd_idx] = 0;
            self.maybe_invlpg(virt);
            Ok(pde & PHYS_ADDR_MASK_2M)
        }
    }

    /// Maps a hardware MMIO physical range `[phys .. phys + len)` at `self.hhdm_offset + phys`
    /// with strongly Uncacheable flags (`PRESENT | WRITABLE | PCD | PWT | NO_EXECUTE`).
    ///
    /// Automatically splits any overlapping bootloader 2 MiB HHDM huge pages and returns the
    /// exact virtual base address (`hhdm_offset + phys`).
    pub fn map_mmio(
        &mut self,
        phys: u64,
        len: usize,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        if len == 0 {
            return Err(MapError::InvalidRange);
        }
        let virt = self.hhdm_offset.wrapping_add(phys);
        self.map_mmio_at(virt, phys, len, frames)?;
        Ok(virt)
    }

    /// Maps a hardware MMIO physical range `[phys .. phys + len)` at an explicit virtual address
    /// `virt` with Uncacheable flags (`PCD | PWT | NO_EXECUTE`).
    pub fn map_mmio_at(
        &mut self,
        virt: u64,
        phys: u64,
        len: usize,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        if len == 0 {
            return Err(MapError::InvalidRange);
        }
        let page_off = phys & (PAGE_SIZE_U64 - 1);
        if (virt & (PAGE_SIZE_U64 - 1)) != page_off {
            return Err(MapError::UnalignedAddress);
        }
        let start_phys = align_down(phys, PAGE_SIZE_U64);
        let start_virt = align_down(virt, PAGE_SIZE_U64);
        let end_phys = align_up(
            phys.checked_add(len as u64).ok_or(MapError::InvalidRange)?,
            PAGE_SIZE_U64,
        );

        let mut cur_phys = start_phys;
        let mut cur_virt = start_virt;
        while cur_phys < end_phys {
            self.map_4k_or_replace(cur_virt, cur_phys, PageFlags::MMIO_UC, frames)?;
            cur_phys += PAGE_SIZE_U64;
            cur_virt = cur_virt.wrapping_add(PAGE_SIZE_U64);
        }
        Ok(virt)
    }

    /// Maps a GPU VRAM linear framebuffer `[phys .. phys + len)` at `self.hhdm_offset + phys`
    /// with PAT **Write-Combining (`WC`)** flags (`PAT_INDEX_WC = 1`: `PWT | NO_EXECUTE`, matching
    /// `kernel-arch`'s `IA32_PAT` setup) for maximum video memory write bandwidth.
    ///
    /// Automatically uses 2 MiB huge pages for aligned 2 MiB chunks (minimizing TLB misses) and
    /// 4 KiB pages (splitting any 2 MiB HHDM page if needed) for unaligned head/tail regions.
    pub fn map_framebuffer_wc(
        &mut self,
        phys: u64,
        len: usize,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        if len == 0 {
            return Err(MapError::InvalidRange);
        }
        let virt = self.hhdm_offset.wrapping_add(phys);
        self.map_framebuffer_wc_at(virt, phys, len, frames)?;
        Ok(virt)
    }

    /// Maps a GPU VRAM linear framebuffer `[phys .. phys + len)` at explicit virtual address
    /// `virt` with PAT Write-Combining (`WC`) flags.
    pub fn map_framebuffer_wc_at(
        &mut self,
        virt: u64,
        phys: u64,
        len: usize,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        if len == 0 {
            return Err(MapError::InvalidRange);
        }
        let page_off = phys & (PAGE_SIZE_U64 - 1);
        if (virt & (PAGE_SIZE_U64 - 1)) != page_off {
            return Err(MapError::UnalignedAddress);
        }
        let start_phys = align_down(phys, PAGE_SIZE_U64);
        let start_virt = align_down(virt, PAGE_SIZE_U64);
        let end_phys = align_up(
            phys.checked_add(len as u64).ok_or(MapError::InvalidRange)?,
            PAGE_SIZE_U64,
        );

        let mut cur_phys = start_phys;
        let mut cur_virt = start_virt;
        while cur_phys < end_phys {
            let remaining = end_phys - cur_phys;
            let can_use_2m = remaining >= HUGE_PAGE_SIZE_U64
                && (cur_phys & (HUGE_PAGE_SIZE_U64 - 1)) == 0
                && (cur_virt & (HUGE_PAGE_SIZE_U64 - 1)) == 0;

            if can_use_2m {
                // Attempt 2 MiB WC mapping; if a 4 KiB PT already exists for this 2 MiB range,
                // fall back seamlessly to updating its 4 KiB PTEs with WC flags.
                match self.map_2m_or_replace(
                    cur_virt,
                    cur_phys,
                    PageFlags::FRAMEBUFFER_WC_2M,
                    frames,
                ) {
                    Ok(()) => {
                        cur_phys += HUGE_PAGE_SIZE_U64;
                        cur_virt = cur_virt.wrapping_add(HUGE_PAGE_SIZE_U64);
                        continue;
                    }
                    Err(MapError::HugePageConflict) => {}
                    Err(e) => return Err(e),
                }
            }

            self.map_4k_or_replace(cur_virt, cur_phys, PageFlags::FRAMEBUFFER_WC, frames)?;
            cur_phys += PAGE_SIZE_U64;
            cur_virt = cur_virt.wrapping_add(PAGE_SIZE_U64);
        }

        Ok(virt)
    }

    /// Creates a new isolated per-process PML4 address space by allocating a zeroed PML4 frame
    /// and cloning all upper-half kernel mappings (`PML4[256..512]`: HHDM, kernel ELF, heap,
    /// MMIO, framebuffer, LAPIC) while leaving lower-half user entries (`PML4[0..256]`) empty.
    pub fn create_user_address_space(
        &self,
        frames: &mut impl FrameSource,
    ) -> Result<PageTableMapper, MapError> {
        let new_pml4_phys = frames.alloc_frame_zeroed().ok_or(MapError::OutOfMemory)?;

        unsafe {
            let src = self.table_ref(self.pml4_phys);
            let dst = &mut *(self
                .table_access_offset
                .wrapping_add(new_pml4_phys & PHYS_ADDR_MASK_4K)
                as *mut PageTable);
            dst.zero();
            dst.entries[KERNEL_PML4_START_INDEX..ENTRIES_PER_TABLE]
                .copy_from_slice(&src.entries[KERNEL_PML4_START_INDEX..ENTRIES_PER_TABLE]);
        }

        Ok(PageTableMapper {
            pml4_phys: new_pml4_phys & PHYS_ADDR_MASK_4K,
            hhdm_offset: self.hhdm_offset,
            table_access_offset: self.table_access_offset,
            flush_tlb: false,
        })
    }

    /// Destroys a user address space created by [`Self::create_user_address_space`], freeing all
    /// lower-half (`0..256`) intermediate page tables (and optionally mapped user leaf frames)
    /// plus the PML4 root frame itself, while leaving shared upper-half kernel tables untouched.
    pub fn destroy_user_address_space(
        mut self,
        frames: &mut impl FrameSource,
        free_leaf_frames: bool,
    ) {
        unsafe {
            for pml4_idx in 0..KERNEL_PML4_START_INDEX {
                let pml4e = self.table_ref(self.pml4_phys).entries[pml4_idx];
                if (pml4e & PageFlags::PRESENT.bits()) == 0 {
                    continue;
                }
                let pdpt_phys = pml4e & PHYS_ADDR_MASK_4K;
                for pdpt_idx in 0..ENTRIES_PER_TABLE {
                    let pdpte = self.table_ref(pdpt_phys).entries[pdpt_idx];
                    if (pdpte & PageFlags::PRESENT.bits()) == 0 {
                        continue;
                    }
                    if (pdpte & PageFlags::HUGE_PAGE.bits()) != 0 {
                        continue;
                    }
                    let pd_phys = pdpte & PHYS_ADDR_MASK_4K;
                    for pd_idx in 0..ENTRIES_PER_TABLE {
                        let pde = self.table_ref(pd_phys).entries[pd_idx];
                        if (pde & PageFlags::PRESENT.bits()) == 0 {
                            continue;
                        }
                        if (pde & PageFlags::HUGE_PAGE.bits()) != 0 {
                            if free_leaf_frames {
                                let base = pde & PHYS_ADDR_MASK_2M;
                                for k in 0..(HUGE_PAGE_SIZE / PAGE_SIZE) {
                                    frames.free_frame(base + (k as u64) * PAGE_SIZE_U64);
                                }
                            }
                            continue;
                        }
                        let pt_phys = pde & PHYS_ADDR_MASK_4K;
                        if free_leaf_frames {
                            for pt_idx in 0..ENTRIES_PER_TABLE {
                                let pte = self.table_ref(pt_phys).entries[pt_idx];
                                if (pte & PageFlags::PRESENT.bits()) != 0 {
                                    frames.free_frame(pte & PHYS_ADDR_MASK_4K);
                                }
                            }
                        }
                        frames.free_frame(pt_phys);
                    }
                    frames.free_frame(pd_phys);
                }
                frames.free_frame(pdpt_phys);
                self.table_mut(self.pml4_phys).entries[pml4_idx] = 0;
            }
        }
        frames.free_frame(self.pml4_phys);
    }

    /// Ensures `table[index]` points to a present next-level page table, allocating a zeroed
    /// frame if absent, and propagating `parent_flags` (e.g. `USER_ACCESSIBLE`) if needed.
    fn ensure_next_table(
        &mut self,
        table_phys: u64,
        index: usize,
        parent_flags: u64,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        let existing = unsafe { self.table_ref(table_phys).entries[index] };
        if (existing & PageFlags::PRESENT.bits()) != 0 {
            if (existing & PageFlags::HUGE_PAGE.bits()) != 0 {
                return Err(MapError::HugePageConflict);
            }
            // Upgrade parent permissions if a child mapping requires WRITABLE or USER_ACCESSIBLE.
            let needed = parent_flags & (PageFlags::WRITABLE.bits() | PageFlags::USER_ACCESSIBLE.bits());
            if (existing & needed) != needed {
                unsafe {
                    self.table_mut(table_phys).entries[index] = existing | needed;
                }
            }
            return Ok(existing & PHYS_ADDR_MASK_4K);
        }

        let new_frame = frames.alloc_frame_zeroed().ok_or(MapError::OutOfMemory)?;
        unsafe {
            self.table_mut(new_frame).zero();
            self.table_mut(table_phys).entries[index] =
                (new_frame & PHYS_ADDR_MASK_4K) | parent_flags;
        }
        Ok(new_frame & PHYS_ADDR_MASK_4K)
    }

    /// Splits a present 2 MiB huge-page PDE at `(pd_phys, pd_idx)` into 512 × 4 KiB PTEs,
    /// faithfully preserving physical base address, permissions, and PAT bits (`PAT_HUGE -> PAT_4K`).
    fn split_2m_entry(
        &mut self,
        pd_phys: u64,
        pd_idx: usize,
        vaddr_in_2m: u64,
        extra_parent_user_bit: u64,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        let huge_pde = unsafe { self.table_ref(pd_phys).entries[pd_idx] };
        let base_phys = huge_pde & PHYS_ADDR_MASK_2M;

        // Preserve all standard leaf flags and translate PAT bit 12 (huge) -> bit 7 (4 KiB).
        let keep_mask = PageFlags::PRESENT.bits()
            | PageFlags::WRITABLE.bits()
            | PageFlags::USER_ACCESSIBLE.bits()
            | PageFlags::WRITE_THROUGH.bits()
            | PageFlags::NO_CACHE.bits()
            | PageFlags::ACCESSED.bits()
            | PageFlags::DIRTY.bits()
            | PageFlags::GLOBAL.bits()
            | PageFlags::NO_EXECUTE.bits();

        let mut leaf_flags_4k = huge_pde & keep_mask;
        if (huge_pde & PageFlags::PAT_HUGE.bits()) != 0 {
            leaf_flags_4k |= PageFlags::PAT_4K.bits();
        }

        let pt_phys = frames.alloc_frame_zeroed().ok_or(MapError::OutOfMemory)?;
        unsafe {
            let pt = self.table_mut(pt_phys);
            for i in 0..ENTRIES_PER_TABLE {
                pt.entries[i] = (base_phys + (i as u64) * PAGE_SIZE_U64) | leaf_flags_4k;
            }
            let parent_user = (huge_pde & PageFlags::USER_ACCESSIBLE.bits()) | extra_parent_user_bit;
            self.table_mut(pd_phys).entries[pd_idx] = (pt_phys & PHYS_ADDR_MASK_4K)
                | PageFlags::PRESENT.bits()
                | PageFlags::WRITABLE.bits()
                | parent_user;
        }
        // Invalidate the replaced 2 MiB TLB entry.
        self.maybe_invlpg(align_down(vaddr_in_2m, HUGE_PAGE_SIZE_U64));
        Ok(pt_phys & PHYS_ADDR_MASK_4K)
    }
}

// ============================================================================
// Global Kernel Page Table & x86-64 Hardware CR3 / TLB Primitives
// ============================================================================

/// Global active kernel page table manager protected by [`SpinLock`].
pub static KERNEL_PAGE_TABLE: SpinLock<Option<PageTableMapper>> = SpinLock::new(None);

/// Initializes the global HHDM offset and installs the kernel's root PML4 into [`KERNEL_PAGE_TABLE`].
///
/// # Safety
/// `pml4_phys` must be the active kernel PML4 physical address and `hhdm` must map all page tables.
pub unsafe fn init_kernel_page_table(pml4_phys: u64, hhdm: u64) {
    init_hhdm(hhdm);
    *KERNEL_PAGE_TABLE.lock() = Some(PageTableMapper::new(pml4_phys, hhdm));
}

/// Convenience wrapper mapping MMIO Uncacheable memory in the global kernel page table
/// using the global [`crate::frame::FRAME_ALLOCATOR`].
pub fn map_mmio(phys: u64, len: usize) -> Result<u64, MapError> {
    let mut pt_guard = KERNEL_PAGE_TABLE.lock();
    let mapper = pt_guard.as_mut().ok_or(MapError::NotMapped)?;
    let mut frames = crate::frame::FRAME_ALLOCATOR.lock();
    mapper.map_mmio(phys, len, &mut *frames)
}

/// Convenience wrapper mapping a GPU framebuffer with PAT Write-Combining (`WC`) in the
/// global kernel page table using the global [`crate::frame::FRAME_ALLOCATOR`].
pub fn map_framebuffer_wc(phys: u64, len: usize) -> Result<u64, MapError> {
    let mut pt_guard = KERNEL_PAGE_TABLE.lock();
    let mapper = pt_guard.as_mut().ok_or(MapError::NotMapped)?;
    let mut frames = crate::frame::FRAME_ALLOCATOR.lock();
    mapper.map_framebuffer_wc(phys, len, &mut *frames)
}

/// Reads the current physical PML4 address from x86-64 `CR3`.
#[inline]
pub fn read_cr3() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let cr3: u64;
        // Safety: reading CR3 in Ring 0 has no side effects.
        unsafe {
            core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        }
        cr3 & PHYS_ADDR_MASK_4K
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Loads a new PML4 physical address into x86-64 `CR3`, switching address spaces and flushing
/// non-global TLB entries.
///
/// # Safety
/// `pml4_phys` must point to a valid 4-level page table that maps the currently executing kernel
/// code, stack, and IDT identically to the active kernel upper half.
#[inline]
pub unsafe fn write_cr3(pml4_phys: u64) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let aligned = pml4_phys & PHYS_ADDR_MASK_4K;
        core::arch::asm!("mov cr3, {}", in(reg) aligned, options(nostack, preserves_flags));
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = pml4_phys;
    }
}

/// Invalidates the TLB entry for virtual address `vaddr` on the current CPU core (`invlpg`).
#[inline]
pub fn invlpg(vaddr: u64) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // Safety: `invlpg` is architectural and safe for any virtual address in Ring 0.
        unsafe {
            core::arch::asm!("invlpg [{}]", in(reg) vaddr, options(nostack, preserves_flags));
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = vaddr;
    }
}

/// Flushes all non-global TLB entries on the current CPU core by reloading `CR3`.
#[inline]
pub fn flush_tlb_all() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let cr3 = read_cr3();
        unsafe {
            write_cr3(cr3);
        }
    }
}
