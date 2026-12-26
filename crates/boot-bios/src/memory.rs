//! BIOS E820 memory map conversion, region carving, and Stage 2 physical frame bump allocator.

use astralis_abi::{MemoryKind, MemoryRegion};

/// Maximum number of normalized [`MemoryRegion`] entries exported in `BootInfo`.
pub const MAX_MEMORY_REGIONS: usize = 256;

/// Raw 24-byte BIOS `INT 15h, EAX=0xE820` memory map entry.
#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
pub struct RawE820Entry {
    pub base: u64,
    pub length: u64,
    pub entry_type: u32,
    pub acpi_attrs: u32,
}

impl RawE820Entry {
    /// Returns `true` if this entry is non-empty and not marked ignored by ACPI 3.0.
    pub const fn is_valid(&self) -> bool {
        let len = self.length;
        let attrs = self.acpi_attrs;
        len > 0 && (attrs & 1) != 0
    }

    /// Maps an E820 type integer into [`astralis_abi::MemoryKind`].
    pub const fn memory_kind(&self) -> MemoryKind {
        match self.entry_type {
            1 => MemoryKind::Usable,
            2 => MemoryKind::Reserved,
            3 => MemoryKind::AcpiReclaimable,
            4 => MemoryKind::AcpiNvs,
            5 => MemoryKind::BadMemory,
            _ => MemoryKind::Reserved,
        }
    }
}

/// Fixed-capacity stack/in-place collection of normalized [`MemoryRegion`] entries.
pub struct MemoryMapBuilder {
    pub regions: [MemoryRegion; MAX_MEMORY_REGIONS],
    pub len: usize,
    pub max_phys_end: u64,
}

impl MemoryMapBuilder {
    pub const fn new() -> Self {
        Self {
            regions: [MemoryRegion::new(0, 0, MemoryKind::Reserved); MAX_MEMORY_REGIONS],
            len: 0,
            max_phys_end: 0,
        }
    }

    /// Populates the map from raw BIOS E820 entries.
    pub fn load_e820(&mut self, entries: &[RawE820Entry]) {
        self.len = 0;
        self.max_phys_end = 0;

        for entry in entries {
            if !entry.is_valid() {
                continue;
            }
            let base = entry.base;
            let length = entry.length;
            let end = base.saturating_add(length);
            if end > self.max_phys_end {
                self.max_phys_end = end;
            }
            self.push(MemoryRegion::new(base, length, entry.memory_kind()));
        }

        self.sort_by_base();
    }

    /// Returns the active slice of memory regions.
    pub fn as_slice(&self) -> &[MemoryRegion] {
        &self.regions[..self.len]
    }

    /// Appends a region if capacity allows.
    pub fn push(&mut self, region: MemoryRegion) {
        if region.length == 0 || self.len >= MAX_MEMORY_REGIONS {
            return;
        }
        self.regions[self.len] = region;
        self.len += 1;
    }

    /// Carves `[start, end)` out of any overlapping `MemoryKind::Usable` regions
    /// and records `[start, end)` with `kind`.
    pub fn reserve_range(&mut self, start: u64, end: u64, kind: MemoryKind) {
        if end <= start {
            return;
        }

        let mut next = [MemoryRegion::new(0, 0, MemoryKind::Reserved); MAX_MEMORY_REGIONS];
        let mut next_len = 0usize;

        let mut push_next = |r: MemoryRegion| {
            if r.length > 0 && next_len < MAX_MEMORY_REGIONS {
                next[next_len] = r;
                next_len += 1;
            }
        };

        for i in 0..self.len {
            let r = self.regions[i];
            let r_start = r.base;
            let r_end = r.end();

            if r.kind != MemoryKind::Usable || r_end <= start || r_start >= end {
                push_next(r);
                continue;
            }

            // Left remainder before reserved range.
            if r_start < start {
                push_next(MemoryRegion::new(r_start, start - r_start, MemoryKind::Usable));
            }
            // Right remainder after reserved range.
            if r_end > end {
                push_next(MemoryRegion::new(end, r_end - end, MemoryKind::Usable));
            }
        }

        push_next(MemoryRegion::new(start, end - start, kind));

        self.regions = next;
        self.len = next_len;
        self.sort_by_base();
    }

    /// Finds the first usable E820 region starting at or above `min_addr` that can
    /// hold at least `min_bytes` (4 KiB page-aligned).
    pub fn find_usable_region(&self, min_addr: u64, min_bytes: u64) -> Option<(u64, u64)> {
        for r in self.as_slice() {
            if r.kind != MemoryKind::Usable {
                continue;
            }
            let r_end = r.end();
            if r_end <= min_addr {
                continue;
            }
            let start = align_up(r.base.max(min_addr), 4096);
            if start < r_end && r_end - start >= min_bytes {
                return Some((start, r_end));
            }
        }
        None
    }

    fn sort_by_base(&mut self) {
        // Simple insertion sort (no_std, fast for <= 256 mostly-sorted E820 entries).
        for i in 1..self.len {
            let key = self.regions[i];
            let mut j = i;
            while j > 0 && self.regions[j - 1].base > key.base {
                self.regions[j] = self.regions[j - 1];
                j -= 1;
            }
            self.regions[j] = key;
        }
    }
}

/// Simple contiguous physical bump allocator operating inside a validated usable RAM window.
pub struct PhysBumpAllocator {
    start: u64,
    cursor: u64,
    limit: u64,
}

impl PhysBumpAllocator {
    /// Creates a new bump allocator spanning `[start, limit)` (page-aligned up).
    pub const fn new(start: u64, limit: u64) -> Self {
        let aligned = align_up(start, 4096);
        Self {
            start: aligned,
            cursor: aligned,
            limit,
        }
    }

    /// Start of the allocated physical range.
    pub const fn range_start(&self) -> u64 {
        self.start
    }

    /// Current exclusive end of allocated physical memory (page-aligned).
    pub const fn range_end(&self) -> u64 {
        align_up(self.cursor, 4096)
    }

    /// Allocates `bytes` with `align` (must be power of two) and returns its physical base.
    pub fn alloc_raw(&mut self, bytes: usize, align: usize) -> Option<u64> {
        let align_u64 = (align.max(1)) as u64;
        let base = align_up(self.cursor, align_u64);
        let end = base.checked_add(bytes as u64)?;
        if end > self.limit {
            return None;
        }
        self.cursor = end;
        Some(base)
    }

    /// Allocates `pages` contiguous 4 KiB pages and zeroes them in identity-mapped memory.
    ///
    /// # Safety
    /// Identity mapping must cover `[start, limit)`.
    pub unsafe fn alloc_zeroed_pages(&mut self, pages: usize) -> Option<u64> {
        let bytes = pages.checked_mul(4096)?;
        let phys = self.alloc_raw(bytes, 4096)?;
        core::ptr::write_bytes(phys as *mut u8, 0, bytes);
        Some(phys)
    }
}

#[inline]
pub const fn align_up(val: u64, align: u64) -> u64 {
    (val + align - 1) & !(align - 1)
}

#[inline]
pub const fn align_down(val: u64, align: u64) -> u64 {
    val & !(align - 1)
}
