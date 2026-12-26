//! High-performance 64-bit Physical Frame & Contiguous DMA Allocator.
//!
//! Features:
//! - Supports arbitrary 64-bit physical addresses cleanly (>4 GiB RAM, sparse PCI MMIO holes).
//! - Initialized directly from `astralis_abi::BootInfo` / `MemoryRegion` slices (UEFI MemoryMap or BIOS E820)
//!   with zero kernel-heap dependency on bare metal (bitmap carved into usable physical RAM via HHDM).
//! - O(1) amortized 4 KiB single-frame allocation/freeing via 64-bit word cursors + hardware `TZCNT`.
//! - Power-of-two buddy allocation (`alloc_order` / `free_order`) up to 8 MiB blocks with per-order hints.
//! - Arbitrary contiguous aligned DMA allocation (`alloc_contiguous(count, align_pages)` and
//!   `alloc_contiguous_below(..., max_phys)`), automatically zeroed for AHCI, NVMe, xHCI, NIC, and GPU buffers.
//! - Defensive region normalization: merges overlapping `Usable` regions, subtracts any overlapping
//!   non-usable/kernel/initrd/framebuffer regions, and prevents double-free or metadata corruption.

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use astralis_abi::{BootInfo, MemoryKind, MemoryRegion, SpinLock};

/// Standard x86-64 4 KiB page size in bytes.
pub const PAGE_SIZE: usize = 4096;
/// Standard x86-64 4 KiB page size as `u64`.
pub const PAGE_SIZE_U64: u64 = 4096;
/// `log2(PAGE_SIZE)`.
pub const PAGE_SHIFT: u32 = 12;

/// x86-64 2 MiB huge page size in bytes.
pub const HUGE_PAGE_SIZE: usize = 2 * 1024 * 1024;
/// x86-64 2 MiB huge page size as `u64`.
pub const HUGE_PAGE_SIZE_U64: u64 = 2 * 1024 * 1024;
/// `log2(HUGE_PAGE_SIZE)`.
pub const HUGE_PAGE_SHIFT: u32 = 21;

/// Default minimum safe physical address on bare-metal x86-64 (1 MiB).
/// Preserves real-mode IVT, BDA, EBDA, BIOS tables, VGA memory, and SMP AP trampoline (`0x8000`).
pub const MIN_SAFE_PHYS_ADDR: u64 = 0x0010_0000;

/// Maximum number of disjoint usable physical RAM zones tracked simultaneously.
pub const MAX_ZONES: usize = 64;

/// Maximum power-of-two buddy order (`2^11 = 2048` frames = 8 MiB).
pub const MAX_BUDDY_ORDER: u32 = 11;

/// Aligns `addr` upward to the next multiple of `align` (power of two).
#[inline]
pub const fn align_up(addr: u64, align: u64) -> u64 {
    if align <= 1 {
        return addr;
    }
    let mask = align - 1;
    addr.saturating_add(mask) & !mask
}

/// Aligns `addr` downward to the previous multiple of `align` (power of two).
#[inline]
pub const fn align_down(addr: u64, align: u64) -> u64 {
    if align <= 1 {
        return addr;
    }
    addr & !(align - 1)
}

/// Errors returned while initializing the physical frame allocator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameAllocError {
    /// No usable physical memory regions remained after clamping and overlap subtraction.
    NoUsableMemory,
    /// No single usable zone was large enough to hold the frame tracking bitmap.
    BitmapAllocationFailed,
    /// Provided `BootInfo` failed magic/version validation.
    InvalidBootInfo,
}

impl fmt::Display for FrameAllocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUsableMemory => write!(f, "no usable physical memory regions available"),
            Self::BitmapAllocationFailed => {
                write!(f, "no usable physical region large enough for frame bitmap")
            }
            Self::InvalidBootInfo => write!(f, "invalid BootInfo magic or ABI version"),
        }
    }
}

/// Snapshot of physical memory accounting metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameStats {
    /// Total physical RAM reported across RAM memory-map entries (bytes).
    pub total_bytes: u64,
    /// Total page-aligned usable bytes managed by the allocator.
    pub usable_bytes: u64,
    /// Bytes currently in use (non-usable RAM + metadata + allocated frames).
    pub used_bytes: u64,
    /// Bytes currently free and available for allocation.
    pub free_bytes: u64,
    /// Bytes occupied by the allocator's internal physical bitmap (0 for unmapped/owned bitmaps).
    pub metadata_bytes: u64,
    /// Number of active disjoint physical zones.
    pub zone_count: usize,
}

/// Trait implemented by physical frame sources used by the page table manager.
pub trait FrameSource {
    /// Allocates a single 4 KiB physical frame, returning its page-aligned physical address.
    fn alloc_frame(&mut self) -> Option<u64>;

    /// Allocates a single 4 KiB physical frame and zeroes its contents.
    fn alloc_frame_zeroed(&mut self) -> Option<u64>;

    /// Frees a previously allocated 4 KiB physical frame. Returns `true` if freed.
    fn free_frame(&mut self, phys: u64) -> bool;
}

/// Backing storage for the zone bitmaps.
///
/// - On bare metal (or simulated physical buffers), `Raw` points directly into physical RAM
///   accessed via HHDM with zero heap allocation.
/// - In host unit tests testing huge (>4 GiB) unmapped physical addresses, `Owned` holds the
///   bitmap in host memory without dereferencing simulated physical addresses.
enum BitmapStorage {
    Empty,
    Raw { ptr: *mut u64, len: usize },
    Owned(Vec<u64>),
}

// Safety: `BitmapStorage` is exclusively mutated under `&mut self` (or via `SpinLock`).
unsafe impl Send for BitmapStorage {}

impl BitmapStorage {
    #[inline]
    fn as_slice(&self) -> &[u64] {
        match self {
            Self::Empty => &[],
            Self::Raw { ptr, len } => {
                if ptr.is_null() || *len == 0 {
                    &[]
                } else {
                    // Safety: `ptr` was initialized with `len` valid `u64` words during init.
                    unsafe { core::slice::from_raw_parts(*ptr, *len) }
                }
            }
            Self::Owned(v) => v.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u64] {
        match self {
            Self::Empty => &mut [],
            Self::Raw { ptr, len } => {
                if ptr.is_null() || *len == 0 {
                    &mut []
                } else {
                    // Safety: `ptr` was initialized with `len` valid `u64` words and `&mut self` guarantees exclusivity.
                    unsafe { core::slice::from_raw_parts_mut(*ptr, *len) }
                }
            }
            Self::Owned(v) => v.as_mut_slice(),
        }
    }
}

/// A single contiguous page-aligned usable physical RAM zone.
#[derive(Debug, Clone, Copy)]
struct MemoryZone {
    /// Physical frame number (`phys >> 12`) of frame 0 in this zone.
    base_pfn: u64,
    /// Total 4 KiB frames in this zone.
    frame_count: usize,
    /// Currently free 4 KiB frames in this zone.
    free_frames: usize,
    /// Starting `u64` word index inside the combined bitmap.
    bitmap_offset: usize,
    /// Number of `u64` words backing this zone (`ceil(frame_count / 64)`).
    bitmap_words: usize,
    /// Fast scan cursor (relative word offset `0..bitmap_words`).
    next_free_word: usize,
    /// Per-order buddy search hints (relative word offset `0..bitmap_words`).
    order_hints: [usize; (MAX_BUDDY_ORDER as usize) + 1],
    /// Leading frames in this zone reserved for the allocator's bitmap (cannot be freed).
    reserved_prefix_frames: usize,
}

impl MemoryZone {
    const fn empty() -> Self {
        Self {
            base_pfn: 0,
            frame_count: 0,
            free_frames: 0,
            bitmap_offset: 0,
            bitmap_words: 0,
            next_free_word: 0,
            order_hints: [0; (MAX_BUDDY_ORDER as usize) + 1],
            reserved_prefix_frames: 0,
        }
    }

    #[inline]
    const fn end_pfn(&self) -> u64 {
        self.base_pfn + self.frame_count as u64
    }

    #[inline]
    fn reset_hints_to(&mut self, word_idx: usize) {
        if word_idx < self.next_free_word {
            self.next_free_word = word_idx;
        }
        for hint in &mut self.order_hints {
            if word_idx < *hint {
                *hint = word_idx;
            }
        }
    }
}

/// A closed-open physical address interval `[start, end)`.
#[derive(Debug, Clone, Copy)]
struct PhysRange {
    start: u64,
    end: u64,
}

/// High-performance 64-bit physical frame and contiguous DMA allocator.
pub struct FrameAllocator {
    zones: [MemoryZone; MAX_ZONES],
    zone_count: usize,
    bitmap: BitmapStorage,
    /// HHDM virtual offset used to zero newly allocated frames (`None` in unmapped virtual test mode).
    hhdm_offset: Option<u64>,
    total_bytes: u64,
    usable_bytes: u64,
    free_frames_total: u64,
    metadata_bytes: u64,
}

impl FrameAllocator {
    /// Creates an empty uninitialized `FrameAllocator` suitable for `static` declaration.
    pub const fn new() -> Self {
        Self {
            zones: [MemoryZone::empty(); MAX_ZONES],
            zone_count: 0,
            bitmap: BitmapStorage::Empty,
            hhdm_offset: None,
            total_bytes: 0,
            usable_bytes: 0,
            free_frames_total: 0,
            metadata_bytes: 0,
        }
    }

    /// Initializes the frame allocator from a validated [`BootInfo`], carving its bitmap directly
    /// from usable physical RAM via `boot_info.hhdm_offset` and automatically reserving the kernel
    /// image, initrd payload, framebuffer, and boot memory map array.
    ///
    /// # Safety
    /// - `boot_info.memory_map_ptr` must point to a valid array of `boot_info.memory_map_len`
    ///   [`MemoryRegion`] entries.
    /// - All usable physical RAM in the memory map must be identity/direct mapped at
    ///   `boot_info.hhdm_offset + phys` as readable and writable memory.
    pub unsafe fn init_from_boot_info(
        &mut self,
        boot_info: &BootInfo,
    ) -> Result<(), FrameAllocError> {
        if !boot_info.is_valid() {
            return Err(FrameAllocError::InvalidBootInfo);
        }
        let regions = boot_info.memory_regions();
        let hhdm = boot_info.hhdm_offset;

        // Collect extra critical physical ranges from BootInfo so they can never be handed out.
        let mut extra_reserved = [PhysRange { start: 0, end: 0 }; 4];
        let mut extra_count = 0usize;

        if boot_info.kernel_phys_base != 0 && boot_info.kernel_size > 0 {
            extra_reserved[extra_count] = PhysRange {
                start: align_down(boot_info.kernel_phys_base, PAGE_SIZE_U64),
                end: align_up(
                    boot_info
                        .kernel_phys_base
                        .saturating_add(boot_info.kernel_size as u64),
                    PAGE_SIZE_U64,
                ),
            };
            extra_count += 1;
        }
        if boot_info.initrd_phys != 0 && boot_info.initrd_len > 0 {
            extra_reserved[extra_count] = PhysRange {
                start: align_down(boot_info.initrd_phys, PAGE_SIZE_U64),
                end: align_up(
                    boot_info
                        .initrd_phys
                        .saturating_add(boot_info.initrd_len as u64),
                    PAGE_SIZE_U64,
                ),
            };
            extra_count += 1;
        }
        if boot_info.framebuffer.phys_addr != 0 && boot_info.framebuffer.size > 0 {
            extra_reserved[extra_count] = PhysRange {
                start: align_down(boot_info.framebuffer.phys_addr, PAGE_SIZE_U64),
                end: align_up(
                    boot_info
                        .framebuffer
                        .phys_addr
                        .saturating_add(boot_info.framebuffer.size as u64),
                    PAGE_SIZE_U64,
                ),
            };
            extra_count += 1;
        }
        if boot_info.memory_map_ptr != 0 && boot_info.memory_map_len > 0 {
            let mm_phys = if boot_info.memory_map_ptr >= hhdm {
                boot_info.memory_map_ptr - hhdm
            } else {
                boot_info.memory_map_ptr
            };
            let mm_bytes = (boot_info.memory_map_len * core::mem::size_of::<MemoryRegion>()) as u64;
            extra_reserved[extra_count] = PhysRange {
                start: align_down(mm_phys, PAGE_SIZE_U64),
                end: align_up(mm_phys.saturating_add(mm_bytes), PAGE_SIZE_U64),
            };
            extra_count += 1;
        }

        self.init_from_regions_mapped_with_options(
            regions,
            hhdm,
            MIN_SAFE_PHYS_ADDR,
            &extra_reserved[..extra_count],
        )
    }

    /// Initializes the frame allocator from a `MemoryRegion` slice using `hhdm_offset` to store
    /// the bitmap directly inside usable physical RAM and to zero allocated DMA frames.
    ///
    /// Automatically clamps physical memory below [`MIN_SAFE_PHYS_ADDR`] (1 MiB).
    ///
    /// # Safety
    /// All usable physical RAM described by `regions` must be writable at `hhdm_offset + phys`.
    pub unsafe fn init_from_regions(
        &mut self,
        regions: &[MemoryRegion],
        hhdm_offset: u64,
    ) -> Result<(), FrameAllocError> {
        self.init_from_regions_mapped_with_options(regions, hhdm_offset, MIN_SAFE_PHYS_ADDR, &[])
    }

    /// Initializes the frame allocator over a mapped simulated physical RAM buffer (allowing
    /// `min_phys_addr = 0`, ideal for host integration tests with real simulated RAM).
    ///
    /// # Safety
    /// Every usable physical byte `p` in `regions` (at or above `min_phys_addr`) must be valid
    /// readable/writable memory at virtual address `hhdm_offset.wrapping_add(p)`.
    pub unsafe fn init_from_regions_mapped_with_min(
        &mut self,
        regions: &[MemoryRegion],
        hhdm_offset: u64,
        min_phys_addr: u64,
    ) -> Result<(), FrameAllocError> {
        self.init_from_regions_mapped_with_options(regions, hhdm_offset, min_phys_addr, &[])
    }

    /// Initializes the frame allocator with an owned heap bitmap and NO physical dereferencing.
    ///
    /// This enables deterministic host unit tests over arbitrary 64-bit physical memory maps
    /// (e.g., 16 GiB / 64 GiB RAM layouts above 4 GiB) without allocating gigabytes on the host.
    pub fn init_unmapped(
        &mut self,
        regions: &[MemoryRegion],
        min_phys_addr: u64,
    ) -> Result<(), FrameAllocError> {
        let (zones, zone_count, total_ram, total_words) =
            build_normalized_zones(regions, min_phys_addr, &[])?;

        let mut owned = vec![0u64; total_words];
        let mut usable_frames = 0u64;

        self.zones = zones;
        self.zone_count = zone_count;

        for zone in &mut self.zones[..self.zone_count] {
            mask_trailing_bits(
                &mut owned[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words],
                zone.frame_count,
            );
            usable_frames += zone.frame_count as u64;
        }

        self.bitmap = BitmapStorage::Owned(owned);
        self.hhdm_offset = None;
        self.usable_bytes = usable_frames * PAGE_SIZE_U64;
        self.total_bytes = total_ram.max(self.usable_bytes);
        self.free_frames_total = usable_frames;
        self.metadata_bytes = 0;

        Ok(())
    }

    unsafe fn init_from_regions_mapped_with_options(
        &mut self,
        regions: &[MemoryRegion],
        hhdm_offset: u64,
        min_phys_addr: u64,
        extra_reserved: &[PhysRange],
    ) -> Result<(), FrameAllocError> {
        let (mut zones, zone_count, total_ram, total_words) =
            build_normalized_zones(regions, min_phys_addr, extra_reserved)?;

        let bitmap_bytes = total_words
            .checked_mul(core::mem::size_of::<u64>())
            .ok_or(FrameAllocError::BitmapAllocationFailed)?;
        let bitmap_frames = (bitmap_bytes + PAGE_SIZE - 1) / PAGE_SIZE;

        // Place the bitmap at the start of the first zone large enough to hold it.
        let mut chosen_zone = None;
        for (idx, zone) in zones[..zone_count].iter().enumerate() {
            if zone.frame_count >= bitmap_frames {
                chosen_zone = Some(idx);
                break;
            }
        }
        let chosen_idx = chosen_zone.ok_or(FrameAllocError::BitmapAllocationFailed)?;
        let bitmap_phys = zones[chosen_idx].base_pfn << PAGE_SHIFT;
        let bitmap_virt = hhdm_offset.wrapping_add(bitmap_phys) as *mut u64;

        // Zero-initialize the physical bitmap area.
        core::ptr::write_bytes(bitmap_virt as *mut u8, 0, bitmap_frames * PAGE_SIZE);

        let bitmap_slice = core::slice::from_raw_parts_mut(bitmap_virt, total_words);

        let mut usable_frames = 0u64;
        for zone in &mut zones[..zone_count] {
            mask_trailing_bits(
                &mut bitmap_slice[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words],
                zone.frame_count,
            );
            usable_frames += zone.frame_count as u64;
        }

        // Reserve the leading bitmap frames inside `chosen_idx` so they can never be allocated or freed.
        {
            let zone = &mut zones[chosen_idx];
            let zbits =
                &mut bitmap_slice[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words];
            set_bit_range(zbits, 0, bitmap_frames);
            zone.reserved_prefix_frames = bitmap_frames;
            zone.free_frames -= bitmap_frames;
            let first_word = bitmap_frames / 64;
            zone.next_free_word = first_word;
            for hint in &mut zone.order_hints {
                *hint = first_word;
            }
        }

        self.zones = zones;
        self.zone_count = zone_count;
        self.bitmap = BitmapStorage::Raw {
            ptr: bitmap_virt,
            len: total_words,
        };
        self.hhdm_offset = Some(hhdm_offset);
        self.usable_bytes = usable_frames * PAGE_SIZE_U64;
        self.total_bytes = total_ram.max(self.usable_bytes);
        self.free_frames_total = usable_frames - bitmap_frames as u64;
        self.metadata_bytes = (bitmap_frames as u64) * PAGE_SIZE_U64;

        Ok(())
    }

    /// Returns `true` if the allocator has been initialized with at least one zone.
    #[inline]
    pub const fn is_initialized(&self) -> bool {
        self.zone_count > 0
    }

    /// Returns the number of active physical memory zones.
    #[inline]
    pub const fn zone_count(&self) -> usize {
        self.zone_count
    }

    /// Total physical RAM reported by the memory map (bytes).
    #[inline]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Total page-aligned usable RAM managed by this allocator (bytes).
    #[inline]
    pub const fn usable_bytes(&self) -> u64 {
        self.usable_bytes
    }

    /// Currently free physical memory available for allocation (bytes).
    #[inline]
    pub const fn free_bytes(&self) -> u64 {
        self.free_frames_total * PAGE_SIZE_U64
    }

    /// Currently used physical memory (bytes), maintaining `used_bytes + free_bytes == total_bytes`.
    #[inline]
    pub const fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes())
    }

    /// Bytes reserved for the allocator's internal physical bitmap.
    #[inline]
    pub const fn metadata_bytes(&self) -> u64 {
        self.metadata_bytes
    }

    /// Returns a unified [`FrameStats`] snapshot.
    #[inline]
    pub const fn stats(&self) -> FrameStats {
        FrameStats {
            total_bytes: self.total_bytes,
            usable_bytes: self.usable_bytes,
            used_bytes: self.used_bytes(),
            free_bytes: self.free_bytes(),
            metadata_bytes: self.metadata_bytes,
            zone_count: self.zone_count,
        }
    }

    /// Allocates a single 4 KiB physical frame (contents unspecified).
    pub fn alloc_frame(&mut self) -> Option<u64> {
        if self.free_frames_total == 0 {
            return None;
        }

        let bitmap = self.bitmap.as_mut_slice();
        for zone in &mut self.zones[..self.zone_count] {
            if zone.free_frames == 0 {
                continue;
            }
            let zbits = &mut bitmap[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words];
            let start_word = zone.next_free_word.min(zone.bitmap_words);

            // Fast scan from cursor to end, then wrap around if needed.
            if let Some((word_idx, bit)) = find_first_zero_bit(zbits, start_word, zone.bitmap_words)
                .or_else(|| find_first_zero_bit(zbits, 0, start_word))
            {
                zbits[word_idx] |= 1u64 << bit;
                zone.free_frames -= 1;
                zone.next_free_word = if zbits[word_idx] == u64::MAX {
                    word_idx + 1
                } else {
                    word_idx
                };
                self.free_frames_total -= 1;

                let frame_idx = (word_idx * 64 + bit) as u64;
                return Some((zone.base_pfn + frame_idx) << PAGE_SHIFT);
            }
        }
        None
    }

    /// Allocates a single 4 KiB physical frame and zeroes all 4096 bytes when HHDM backing is active.
    pub fn alloc_frame_zeroed(&mut self) -> Option<u64> {
        let phys = self.alloc_frame()?;
        self.zero_phys_range(phys, PAGE_SIZE);
        Some(phys)
    }

    /// Frees a single 4 KiB physical frame.
    ///
    /// Returns `false` if `phys` is unaligned, out of range, part of the allocator's own metadata,
    /// or already free (double-free protection).
    pub fn free_frame(&mut self, phys: u64) -> bool {
        if (phys & (PAGE_SIZE_U64 - 1)) != 0 {
            return false;
        }
        let pfn = phys >> PAGE_SHIFT;
        let Some(zone_idx) = self.find_zone_for_pfn(pfn) else {
            return false;
        };
        let zone = &mut self.zones[zone_idx];
        let offset = (pfn - zone.base_pfn) as usize;
        if offset < zone.reserved_prefix_frames || offset >= zone.frame_count {
            return false;
        }

        let bitmap = self.bitmap.as_mut_slice();
        let zbits = &mut bitmap[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words];
        let word_idx = offset / 64;
        let bit_mask = 1u64 << (offset % 64);

        if (zbits[word_idx] & bit_mask) == 0 {
            // Double-free guard: frame is already free.
            return false;
        }

        zbits[word_idx] &= !bit_mask;
        zone.free_frames += 1;
        zone.reset_hints_to(word_idx);
        self.free_frames_total += 1;
        true
    }

    /// Allocates `count` contiguous 4 KiB physical frames aligned to `align_pages` frames
    /// (`phys % (align_pages * 4096) == 0`), **zeroed** before returning.
    ///
    /// Essential for AHCI FIS/command lists, NVMe SQ/CQ rings, xHCI DCBAA/TRB rings,
    /// e1000/VMXNET3 TX/RX descriptors, and contiguous GPU DMA buffers.
    pub fn alloc_contiguous(&mut self, count: usize, align_pages: usize) -> Option<u64> {
        self.alloc_contiguous_below(count, align_pages, u64::MAX)
    }

    /// Allocates `count` contiguous 4 KiB physical frames aligned to `align_pages` frames
    /// strictly below physical byte address `max_phys_exclusive` (e.g., `0x1_0000_0000` for 32-bit
    /// DMA hardware), **zeroed** before returning.
    pub fn alloc_contiguous_below(
        &mut self,
        count: usize,
        align_pages: usize,
        max_phys_exclusive: u64,
    ) -> Option<u64> {
        if count == 0 || (self.free_frames_total as usize) < count {
            return None;
        }
        let align = align_pages.max(1) as u64;
        let max_pfn_exclusive = max_phys_exclusive >> PAGE_SHIFT;

        let bitmap = self.bitmap.as_mut_slice();
        for zone in &mut self.zones[..self.zone_count] {
            if zone.free_frames < count || zone.base_pfn >= max_pfn_exclusive {
                continue;
            }
            let zone_max_pfn = zone.end_pfn().min(max_pfn_exclusive);
            let limit_frames = (zone_max_pfn - zone.base_pfn) as usize;
            if limit_frames < count {
                continue;
            }

            let zbits = &mut bitmap[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words];
            let min_start = (zone.next_free_word * 64).max(zone.reserved_prefix_frames);
            if let Some(start_offset) =
                find_aligned_zero_run(zbits, zone.base_pfn, limit_frames, min_start, count, align)
                    .or_else(|| {
                        if min_start > zone.reserved_prefix_frames {
                            find_aligned_zero_run(
                                zbits,
                                zone.base_pfn,
                                limit_frames,
                                zone.reserved_prefix_frames,
                                count,
                                align,
                            )
                        } else {
                            None
                        }
                    })
            {
                set_bit_range(zbits, start_offset, count);
                zone.free_frames -= count;
                self.free_frames_total -= count as u64;
                if start_offset / 64 == zone.next_free_word && zbits[zone.next_free_word] == u64::MAX
                {
                    zone.next_free_word = ((start_offset + count) / 64).min(zone.bitmap_words);
                }

                let phys = (zone.base_pfn + start_offset as u64) << PAGE_SHIFT;
                let total_bytes = count.checked_mul(PAGE_SIZE)?;
                self.zero_phys_range(phys, total_bytes);
                return Some(phys);
            }
        }
        None
    }

    /// Frees `count` contiguous 4 KiB frames starting at `phys`, returning the number of frames
    /// actually freed.
    pub fn free_contiguous(&mut self, phys: u64, count: usize) -> usize {
        if count == 0 || (phys & (PAGE_SIZE_U64 - 1)) != 0 {
            return 0;
        }
        let start_pfn = phys >> PAGE_SHIFT;
        let Some(zone_idx) = self.find_zone_for_pfn(start_pfn) else {
            return 0;
        };
        let zone = &mut self.zones[zone_idx];
        let offset = (start_pfn - zone.base_pfn) as usize;
        if offset < zone.reserved_prefix_frames
            || offset.checked_add(count).map_or(true, |e| e > zone.frame_count)
        {
            // Fall back to safe frame-by-frame free if caller spanned or hit edge bounds.
            let mut freed = 0usize;
            for i in 0..count {
                if let Some(addr) = phys.checked_add((i as u64) * PAGE_SIZE_U64) {
                    if self.free_frame(addr) {
                        freed += 1;
                    }
                }
            }
            return freed;
        }

        let bitmap = self.bitmap.as_mut_slice();
        let zbits = &mut bitmap[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words];
        let freed = clear_bit_range_counted(zbits, offset, count);
        if freed > 0 {
            zone.free_frames += freed;
            zone.reset_hints_to(offset / 64);
            self.free_frames_total += freed as u64;
        }
        freed
    }

    /// Allocates a naturally-aligned power-of-two buddy block of `1 << order` frames
    /// (`order = 0` -> 4 KiB, `order = 9` -> 2 MiB, up to `MAX_BUDDY_ORDER`), zeroed.
    pub fn alloc_order(&mut self, order: u32) -> Option<u64> {
        if order > MAX_BUDDY_ORDER {
            return None;
        }
        let count = 1usize << order;
        let align = count as u64;
        if (self.free_frames_total as usize) < count {
            return None;
        }

        let bitmap = self.bitmap.as_mut_slice();
        let hint_idx = order as usize;
        for zone in &mut self.zones[..self.zone_count] {
            if zone.free_frames < count {
                continue;
            }
            let zbits = &mut bitmap[zone.bitmap_offset..zone.bitmap_offset + zone.bitmap_words];
            let hint_start = (zone.order_hints[hint_idx] * 64).max(zone.reserved_prefix_frames);
            if let Some(start_offset) = find_aligned_zero_run(
                zbits,
                zone.base_pfn,
                zone.frame_count,
                hint_start,
                count,
                align,
            )
            .or_else(|| {
                if hint_start > zone.reserved_prefix_frames {
                    find_aligned_zero_run(
                        zbits,
                        zone.base_pfn,
                        zone.frame_count,
                        zone.reserved_prefix_frames,
                        count,
                        align,
                    )
                } else {
                    None
                }
            }) {
                set_bit_range(zbits, start_offset, count);
                zone.free_frames -= count;
                zone.order_hints[hint_idx] = ((start_offset + count) / 64).min(zone.bitmap_words);
                self.free_frames_total -= count as u64;

                let phys = (zone.base_pfn + start_offset as u64) << PAGE_SHIFT;
                self.zero_phys_range(phys, count * PAGE_SIZE);
                return Some(phys);
            }
        }
        None
    }

    /// Frees a naturally-aligned buddy block of `1 << order` frames allocated via [`Self::alloc_order`].
    ///
    /// Returns `true` only if `phys` is aligned to `(1 << order) * 4096` and all `1 << order`
    /// frames were previously allocated.
    pub fn free_order(&mut self, phys: u64, order: u32) -> bool {
        if order > MAX_BUDDY_ORDER {
            return false;
        }
        let count = 1usize << order;
        let block_bytes = (count as u64) << PAGE_SHIFT;
        if (phys & (block_bytes - 1)) != 0 {
            return false;
        }
        self.free_contiguous(phys, count) == count
    }

    /// Checks whether a given 4 KiB-aligned physical address is currently marked allocated.
    pub fn is_frame_allocated(&self, phys: u64) -> Option<bool> {
        if (phys & (PAGE_SIZE_U64 - 1)) != 0 {
            return None;
        }
        let pfn = phys >> PAGE_SHIFT;
        let zone_idx = self.find_zone_for_pfn(pfn)?;
        let zone = &self.zones[zone_idx];
        let offset = (pfn - zone.base_pfn) as usize;
        let bitmap = self.bitmap.as_slice();
        let word = bitmap[zone.bitmap_offset + offset / 64];
        Some(((word >> (offset % 64)) & 1) != 0)
    }

    /// Returns `(base_phys, length_bytes)` for zone `index`, for diagnostics/telemetry.
    pub fn zone_range(&self, index: usize) -> Option<(u64, u64)> {
        if index >= self.zone_count {
            return None;
        }
        let z = &self.zones[index];
        Some((z.base_pfn << PAGE_SHIFT, (z.frame_count as u64) << PAGE_SHIFT))
    }

    #[inline]
    fn find_zone_for_pfn(&self, pfn: u64) -> Option<usize> {
        // Zones are sorted in strictly ascending non-overlapping order; binary search in O(log Z).
        let mut lo = 0usize;
        let mut hi = self.zone_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let z = &self.zones[mid];
            if pfn < z.base_pfn {
                hi = mid;
            } else if pfn >= z.end_pfn() {
                lo = mid + 1;
            } else {
                return Some(mid);
            }
        }
        None
    }

    #[inline]
    fn zero_phys_range(&self, phys: u64, len: usize) {
        if let Some(hhdm) = self.hhdm_offset {
            let virt = hhdm.wrapping_add(phys) as *mut u8;
            // Safety: caller guaranteed usable physical RAM is writable via `hhdm + phys`.
            unsafe {
                core::ptr::write_bytes(virt, 0, len);
            }
        }
    }
}

impl Default for FrameAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameSource for FrameAllocator {
    #[inline]
    fn alloc_frame(&mut self) -> Option<u64> {
        FrameAllocator::alloc_frame(self)
    }

    #[inline]
    fn alloc_frame_zeroed(&mut self) -> Option<u64> {
        FrameAllocator::alloc_frame_zeroed(self)
    }

    #[inline]
    fn free_frame(&mut self, phys: u64) -> bool {
        FrameAllocator::free_frame(self, phys)
    }
}

// ============================================================================
// Global Physical Frame Allocator API
// ============================================================================

/// Global SMP-safe physical frame allocator protected by [`SpinLock`].
pub static FRAME_ALLOCATOR: SpinLock<FrameAllocator> = SpinLock::new(FrameAllocator::new());

/// Initializes the global physical frame allocator from [`BootInfo`].
///
/// # Safety
/// See [`FrameAllocator::init_from_boot_info`].
pub unsafe fn init_global_from_boot_info(boot_info: &BootInfo) -> Result<(), FrameAllocError> {
    FRAME_ALLOCATOR.lock().init_from_boot_info(boot_info)
}

/// Initializes the global physical frame allocator from raw [`MemoryRegion`]s.
///
/// # Safety
/// See [`FrameAllocator::init_from_regions`].
pub unsafe fn init_global_from_regions(
    regions: &[MemoryRegion],
    hhdm_offset: u64,
) -> Result<(), FrameAllocError> {
    FRAME_ALLOCATOR
        .lock()
        .init_from_regions(regions, hhdm_offset)
}

/// Allocates a single 4 KiB physical frame from the global allocator.
pub fn alloc_frame() -> Option<u64> {
    FRAME_ALLOCATOR.lock().alloc_frame()
}

/// Allocates a single zeroed 4 KiB physical frame from the global allocator.
pub fn alloc_frame_zeroed() -> Option<u64> {
    FRAME_ALLOCATOR.lock().alloc_frame_zeroed()
}

/// Frees a single 4 KiB physical frame back to the global allocator.
pub fn free_frame(phys: u64) -> bool {
    FRAME_ALLOCATOR.lock().free_frame(phys)
}

/// Allocates `count` zeroed contiguous 4 KiB DMA frames aligned to `align_pages` frames.
pub fn alloc_contiguous(count: usize, align_pages: usize) -> Option<u64> {
    FRAME_ALLOCATOR.lock().alloc_contiguous(count, align_pages)
}

/// Allocates `count` zeroed contiguous 4 KiB DMA frames aligned to `align_pages` below `max_phys`.
pub fn alloc_contiguous_below(count: usize, align_pages: usize, max_phys: u64) -> Option<u64> {
    FRAME_ALLOCATOR
        .lock()
        .alloc_contiguous_below(count, align_pages, max_phys)
}

/// Frees `count` contiguous 4 KiB frames back to the global allocator.
pub fn free_contiguous(phys: u64, count: usize) -> usize {
    FRAME_ALLOCATOR.lock().free_contiguous(phys, count)
}

/// Allocates a naturally-aligned zeroed buddy block of `1 << order` frames from the global allocator.
pub fn alloc_order(order: u32) -> Option<u64> {
    FRAME_ALLOCATOR.lock().alloc_order(order)
}

/// Frees a naturally-aligned buddy block of `1 << order` frames back to the global allocator.
pub fn free_order(phys: u64, order: u32) -> bool {
    FRAME_ALLOCATOR.lock().free_order(phys, order)
}

/// Returns real-time physical memory statistics from the global allocator.
pub fn frame_stats() -> FrameStats {
    FRAME_ALLOCATOR.lock().stats()
}

// ============================================================================
// Region Normalization & Bitmap Helpers (zero heap allocation!)
// ============================================================================

fn is_ram_kind(kind: MemoryKind) -> bool {
    matches!(
        kind,
        MemoryKind::Usable
            | MemoryKind::BootloaderReclaimable
            | MemoryKind::KernelAndModules
            | MemoryKind::AcpiReclaimable
            | MemoryKind::AcpiNvs
    )
}

/// Normalizes raw UEFI/E820 `MemoryRegion`s into sorted, non-overlapping, page-aligned usable zones.
///
/// Uses fixed stack arrays so bare-metal initialization works completely before the kernel heap exists.
fn build_normalized_zones(
    regions: &[MemoryRegion],
    min_phys_addr: u64,
    extra_reserved: &[PhysRange],
) -> Result<([MemoryZone; MAX_ZONES], usize, u64, usize), FrameAllocError> {
    const MAX_WORK_RANGES: usize = 256;

    let mut all_ram = [PhysRange { start: 0, end: 0 }; MAX_WORK_RANGES];
    let mut all_ram_len = 0usize;

    let mut usable = [PhysRange { start: 0, end: 0 }; MAX_WORK_RANGES];
    let mut usable_len = 0usize;

    let mut reserved = [PhysRange { start: 0, end: 0 }; MAX_WORK_RANGES];
    let mut reserved_len = 0usize;

    for r in regions {
        if r.length == 0 {
            continue;
        }
        let end = r.end();
        if end <= r.base {
            continue;
        }
        if is_ram_kind(r.kind) && all_ram_len < MAX_WORK_RANGES {
            all_ram[all_ram_len] = PhysRange { start: r.base, end };
            all_ram_len += 1;
        }
        if r.is_usable() {
            let clamped_start = align_up(r.base.max(min_phys_addr), PAGE_SIZE_U64);
            let clamped_end = align_down(end, PAGE_SIZE_U64);
            if clamped_end > clamped_start && usable_len < MAX_WORK_RANGES {
                usable[usable_len] = PhysRange {
                    start: clamped_start,
                    end: clamped_end,
                };
                usable_len += 1;
            }
        } else {
            // Non-usable regions expand outward to page boundaries so partial pages are protected.
            let res_start = align_down(r.base, PAGE_SIZE_U64);
            let res_end = align_up(end, PAGE_SIZE_U64);
            if res_end > res_start && reserved_len < MAX_WORK_RANGES {
                reserved[reserved_len] = PhysRange {
                    start: res_start,
                    end: res_end,
                };
                reserved_len += 1;
            }
        }
    }

    sort_ranges(&mut all_ram[..all_ram_len]);
    all_ram_len = coalesce_ranges(&mut all_ram, all_ram_len);
    let mut total_ram_bytes = 0u64;
    for r in &all_ram[..all_ram_len] {
        total_ram_bytes = total_ram_bytes.saturating_add(r.end - r.start);
    }

    for &ex in extra_reserved {
        if ex.end > ex.start && reserved_len < MAX_WORK_RANGES {
            reserved[reserved_len] = ex;
            reserved_len += 1;
        }
    }

    if usable_len == 0 {
        return Err(FrameAllocError::NoUsableMemory);
    }

    // Sort and coalesce overlapping/adjacent usable ranges.
    sort_ranges(&mut usable[..usable_len]);
    usable_len = coalesce_ranges(&mut usable, usable_len);

    // Subtract every reserved range from the usable list (splitting ranges when needed).
    for r_idx in 0..reserved_len {
        let res = reserved[r_idx];
        let mut next = [PhysRange { start: 0, end: 0 }; MAX_WORK_RANGES];
        let mut next_len = 0usize;

        for u_idx in 0..usable_len {
            let u = usable[u_idx];
            if res.end <= u.start || res.start >= u.end {
                // No overlap.
                if next_len < MAX_WORK_RANGES {
                    next[next_len] = u;
                    next_len += 1;
                }
            } else {
                // Left surviving portion.
                if res.start > u.start && next_len < MAX_WORK_RANGES {
                    next[next_len] = PhysRange {
                        start: u.start,
                        end: res.start,
                    };
                    next_len += 1;
                }
                // Right surviving portion.
                if res.end < u.end && next_len < MAX_WORK_RANGES {
                    next[next_len] = PhysRange {
                        start: res.end,
                        end: u.end,
                    };
                    next_len += 1;
                }
            }
        }
        usable = next;
        usable_len = next_len;
    }

    if usable_len == 0 {
        return Err(FrameAllocError::NoUsableMemory);
    }

    sort_ranges(&mut usable[..usable_len]);
    usable_len = coalesce_ranges(&mut usable, usable_len);

    let zone_count = usable_len.min(MAX_ZONES);
    let mut zones = [MemoryZone::empty(); MAX_ZONES];
    let mut bitmap_cursor = 0usize;

    for i in 0..zone_count {
        let range = usable[i];
        let frame_count_u64 = (range.end - range.start) >> PAGE_SHIFT;
        let frame_count = usize::try_from(frame_count_u64)
            .map_err(|_| FrameAllocError::BitmapAllocationFailed)?;
        let bitmap_words = (frame_count + 63) / 64;

        zones[i] = MemoryZone {
            base_pfn: range.start >> PAGE_SHIFT,
            frame_count,
            free_frames: frame_count,
            bitmap_offset: bitmap_cursor,
            bitmap_words,
            next_free_word: 0,
            order_hints: [0; (MAX_BUDDY_ORDER as usize) + 1],
            reserved_prefix_frames: 0,
        };
        bitmap_cursor = bitmap_cursor
            .checked_add(bitmap_words)
            .ok_or(FrameAllocError::BitmapAllocationFailed)?;
    }

    Ok((zones, zone_count, total_ram_bytes, bitmap_cursor))
}

fn sort_ranges(ranges: &mut [PhysRange]) {
    // Simple insertion sort: zero recursion, O(N) on nearly sorted firmware maps.
    for i in 1..ranges.len() {
        let key = ranges[i];
        let mut j = i;
        while j > 0 && ranges[j - 1].start > key.start {
            ranges[j] = ranges[j - 1];
            j -= 1;
        }
        ranges[j] = key;
    }
}

fn coalesce_ranges(ranges: &mut [PhysRange], len: usize) -> usize {
    if len <= 1 {
        return len;
    }
    let mut out = 0usize;
    for i in 1..len {
        if ranges[i].start <= ranges[out].end {
            if ranges[i].end > ranges[out].end {
                ranges[out].end = ranges[i].end;
            }
        } else {
            out += 1;
            ranges[out] = ranges[i];
        }
    }
    out + 1
}

/// Marks trailing bits beyond `frame_count` in the final `u64` word as `1` (allocated/invalid).
#[inline]
fn mask_trailing_bits(zbits: &mut [u64], frame_count: usize) {
    let rem = frame_count % 64;
    if rem != 0 {
        if let Some(last) = zbits.last_mut() {
            *last |= !((1u64 << rem) - 1);
        }
    }
}

/// Scans `zbits[start_word..end_word]` for the first `0` bit using hardware `trailing_zeros`.
#[inline]
fn find_first_zero_bit(zbits: &[u64], start_word: usize, end_word: usize) -> Option<(usize, usize)> {
    for (idx, &word) in zbits[start_word..end_word].iter().enumerate() {
        if word != u64::MAX {
            let bit = (!word).trailing_zeros() as usize;
            return Some((start_word + idx, bit));
        }
    }
    None
}

/// Rounds `pfn` up to the next multiple of `align` (`align >= 1`).
#[inline]
fn align_up_pfn(pfn: u64, align: u64) -> Option<u64> {
    if align <= 1 {
        return Some(pfn);
    }
    if align.is_power_of_two() {
        let mask = align - 1;
        Some(pfn.checked_add(mask)? & !mask)
    } else {
        let rem = pfn % align;
        if rem == 0 {
            Some(pfn)
        } else {
            pfn.checked_add(align - rem)
        }
    }
}

/// Finds the first run of `count` consecutive zero bits starting at `>= min_start`,
/// globally aligned so `(base_pfn + start) % align == 0` and `start + count <= limit_frames`.
fn find_aligned_zero_run(
    zbits: &[u64],
    base_pfn: u64,
    limit_frames: usize,
    min_start: usize,
    count: usize,
    align: u64,
) -> Option<usize> {
    if count == 0 || min_start.saturating_add(count) > limit_frames {
        return None;
    }

    let first_pfn = align_up_pfn(base_pfn.checked_add(min_start as u64)?, align)?;
    let mut start = usize::try_from(first_pfn - base_pfn).ok()?;

    while start.checked_add(count).map_or(false, |e| e <= limit_frames) {
        let start_word = start / 64;
        if zbits[start_word] == u64::MAX {
            let next_min = (start_word + 1) * 64;
            let next_pfn = align_up_pfn(base_pfn.checked_add(next_min as u64)?, align)?;
            start = usize::try_from(next_pfn - base_pfn).ok()?;
            continue;
        }

        // Verify `[start .. start + count)` word by word.
        let end = start + count;
        let mut cur = start;
        let mut conflict_pos: Option<usize> = None;

        while cur < end {
            let w_idx = cur / 64;
            let bit_lo = cur % 64;
            let bits_in_word = (64 - bit_lo).min(end - cur);
            let mask = if bits_in_word == 64 {
                u64::MAX
            } else {
                ((1u64 << bits_in_word) - 1) << bit_lo
            };

            let hit = zbits[w_idx] & mask;
            if hit != 0 {
                // Skip past the highest colliding bit in this word — no valid run can start at or before it.
                let highest_bit = 63 - hit.leading_zeros() as usize;
                conflict_pos = Some(w_idx * 64 + highest_bit);
                break;
            }
            cur += bits_in_word;
        }

        match conflict_pos {
            None => return Some(start),
            Some(pos) => {
                let next_min = pos + 1;
                let next_pfn = align_up_pfn(base_pfn.checked_add(next_min as u64)?, align)?;
                start = usize::try_from(next_pfn - base_pfn).ok()?;
            }
        }
    }

    None
}

/// Sets bits `[start .. start + count)` in `zbits` to `1`.
fn set_bit_range(zbits: &mut [u64], start: usize, count: usize) {
    let end = start + count;
    let mut cur = start;
    while cur < end {
        let w_idx = cur / 64;
        let bit_lo = cur % 64;
        let bits_in_word = (64 - bit_lo).min(end - cur);
        let mask = if bits_in_word == 64 {
            u64::MAX
        } else {
            ((1u64 << bits_in_word) - 1) << bit_lo
        };
        zbits[w_idx] |= mask;
        cur += bits_in_word;
    }
}

/// Clears bits `[start .. start + count)` in `zbits` to `0`, returning how many `1` bits were cleared.
fn clear_bit_range_counted(zbits: &mut [u64], start: usize, count: usize) -> usize {
    let end = start + count;
    let mut cur = start;
    let mut cleared = 0usize;
    while cur < end {
        let w_idx = cur / 64;
        let bit_lo = cur % 64;
        let bits_in_word = (64 - bit_lo).min(end - cur);
        let mask = if bits_in_word == 64 {
            u64::MAX
        } else {
            ((1u64 << bits_in_word) - 1) << bit_lo
        };
        cleared += (zbits[w_idx] & mask).count_ones() as usize;
        zbits[w_idx] &= !mask;
        cur += bits_in_word;
    }
    cleared
}
