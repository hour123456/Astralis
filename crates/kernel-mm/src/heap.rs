//! High-performance `#[global_allocator]`-ready kernel heap (`AstralisAllocator` / `LockedLinkedListSlabHeap`).
//!
//! Architecture:
//! - **Segregated Size-Class Slab Caches** for small allocations (`16B, 32B, 64B, 128B, 256B, 512B, 1024B, 2048B`):
//!   - Each slab is an aligned 4 KiB page (`16B..1024B`) or 8 KiB page (`2048B`) with an in-page
//!     [`SlabHeader`] located in O(1) via bitmasking (`ptr & !(slab_size - 1)`).
//!   - O(1) push/pop allocation and deallocation with 1-slab empty hysteresis per class and automatic
//!     full slab reclamation back to the coalescing free list under memory pressure.
//!   - O(1) in-place `realloc` when old and new sizes stay in the same slab size class.
//! - **Address-Ordered Coalescing Free-List Fallback** for large allocations (`> 2048B` or `align > 2048`)
//!   and for backing slab pages:
//!   - Strictly sorted by ascending address for immediate bi-directional neighbor coalescing on free.
//!   - Supports arbitrary power-of-two alignments (including page-aligned 4 KiB+ allocations) with zero
//!     leaked alignment padding.
//!   - Supports dynamic heap growth via [`LockedLinkedListSlabHeap::add_region`].
//! - Protected by [`astralis_abi::SpinLock`], zero external dependencies, `#![no_std]` compatible.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicPtr, Ordering};

use astralis_abi::SpinLock;

/// Minimum alignment and block granularity for the coalescing free list (16 bytes).
const MIN_ALIGN: usize = 16;

/// Number of segregated slab size classes (`16B ..= 2048B`).
pub const NUM_SLAB_CLASSES: usize = 8;

/// Segregated slab slot sizes in bytes.
pub const SLAB_CLASS_SIZES: [usize; NUM_SLAB_CLASSES] = [16, 32, 64, 128, 256, 512, 1024, 2048];

/// Magic sentinel stored in [`SlabHeader`] to detect memory corruption in diagnostics.
const SLAB_MAGIC: u32 = 0x534C_4142; // "SLAB"

/// Detailed diagnostic metrics for the kernel heap allocator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapDetailedStats {
    /// Bytes currently allocated to callers (including large-block headers).
    pub used_bytes: usize,
    /// Total bytes managed by this heap across all added regions.
    pub total_bytes: usize,
    /// Peak `used_bytes` observed since initialization.
    pub peak_used_bytes: usize,
    /// Bytes currently held inside active/cached slab pages (allocated + slab-cached free slots).
    pub slab_backed_bytes: usize,
    /// Number of blocks currently on the coalescing large free list.
    pub free_list_blocks: usize,
    /// Size in bytes of the largest contiguous block on the coalescing free list.
    pub largest_free_block: usize,
    /// Total number of successful allocations performed.
    pub alloc_count: u64,
    /// Total number of deallocations performed.
    pub dealloc_count: u64,
}

#[inline]
const fn align_up_usize(val: usize, align: usize) -> usize {
    let mask = align - 1;
    val.saturating_add(mask) & !mask
}

#[inline]
const fn checked_align_up_usize(val: usize, align: usize) -> Option<usize> {
    let mask = align - 1;
    match val.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}

#[inline]
const fn align_down_usize(val: usize, align: usize) -> usize {
    val & !(align - 1)
}

/// Returns the slab page size (and required alignment) for `class_idx`.
#[inline]
const fn slab_page_size(class_idx: usize) -> usize {
    if SLAB_CLASS_SIZES[class_idx] >= 2048 {
        8192
    } else {
        4096
    }
}

/// Maps a [`Layout`] to a slab class index `0..NUM_SLAB_CLASSES`, or `None` if it requires
/// the large coalescing free-list allocator.
#[inline]
const fn slab_class_for_layout(layout: Layout) -> Option<usize> {
    let size = layout.size();
    let align = layout.align();
    let effective = if size >= align { size } else { align };
    if effective > 2048 {
        return None;
    }
    if effective <= 16 {
        Some(0)
    } else if effective <= 32 {
        Some(1)
    } else if effective <= 64 {
        Some(2)
    } else if effective <= 128 {
        Some(3)
    } else if effective <= 256 {
        Some(4)
    } else if effective <= 512 {
        Some(5)
    } else if effective <= 1024 {
        Some(6)
    } else {
        Some(7)
    }
}

/// Intrusive free-slot node stored inside unused slab slots (`size >= 16`).
#[repr(C)]
struct SlabNode {
    next: *mut SlabNode,
}

/// Header placed at offset 0 of every aligned 4 KiB / 8 KiB slab page.
#[repr(C)]
struct SlabHeader {
    next: *mut SlabHeader,
    prev: *mut SlabHeader,
    free_head: *mut SlabNode,
    used_slots: u16,
    total_slots: u16,
    class_idx: u8,
    in_partial_list: bool,
    _pad: [u8; 2],
    magic: u32,
}

/// Intrusive node on the address-ordered coalescing large free list (`size == 16`).
#[repr(C)]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

/// Metadata header stored immediately before every large user allocation (`size == 16`).
#[repr(C)]
struct LargeHeader {
    base: usize,
    total_size: usize,
}

/// Core unlocked slab + coalescing free-list allocator state.
struct SlabHeap {
    /// Doubly-linked lists of non-full slabs per size class.
    partial_slabs: [*mut SlabHeader; NUM_SLAB_CLASSES],
    /// Number of completely empty slabs currently cached for hysteresis (at most 1 per class).
    empty_slab_counts: [usize; NUM_SLAB_CLASSES],
    /// Head of the strictly address-ordered coalescing free list.
    free_head: *mut FreeBlock,
    total_bytes: usize,
    used_bytes: usize,
    peak_used_bytes: usize,
    slab_backed_bytes: usize,
    alloc_count: u64,
    dealloc_count: u64,
}

// Safety: `SlabHeap` is only ever accessed under mutual exclusion inside `SpinLock`.
unsafe impl Send for SlabHeap {}

impl SlabHeap {
    const fn new() -> Self {
        Self {
            partial_slabs: [ptr::null_mut(); NUM_SLAB_CLASSES],
            empty_slab_counts: [0; NUM_SLAB_CLASSES],
            free_head: ptr::null_mut(),
            total_bytes: 0,
            used_bytes: 0,
            peak_used_bytes: 0,
            slab_backed_bytes: 0,
            alloc_count: 0,
            dealloc_count: 0,
        }
    }

    unsafe fn init(&mut self, heap_start: usize, heap_size: usize) {
        *self = Self::new();
        self.add_region(heap_start, heap_size);
    }

    unsafe fn add_region(&mut self, start: usize, size: usize) {
        let Some(raw_end) = start.checked_add(size) else {
            return;
        };
        let aligned_start = align_up_usize(start, MIN_ALIGN);
        let aligned_end = align_down_usize(raw_end, MIN_ALIGN);
        if aligned_end <= aligned_start {
            return;
        }
        let usable = aligned_end - aligned_start;
        if usable < core::mem::size_of::<FreeBlock>() {
            return;
        }
        self.free_raw(aligned_start, usable);
        self.total_bytes = self.total_bytes.saturating_add(usable);
    }

    /// Inserts `[addr .. addr + size)` into the address-ordered free list and coalesces
    /// immediately with adjacent predecessor and/or successor blocks.
    unsafe fn free_raw(&mut self, addr: usize, mut size: usize) {
        debug_assert_eq!(addr % MIN_ALIGN, 0);
        debug_assert_eq!(size % MIN_ALIGN, 0);
        debug_assert!(size >= core::mem::size_of::<FreeBlock>());

        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut curr: *mut FreeBlock = self.free_head;

        while !curr.is_null() && (curr as usize) < addr {
            prev = curr;
            curr = (*curr).next;
        }

        // Coalesce forward with `curr` if immediately contiguous.
        let next = if !curr.is_null() && addr.saturating_add(size) == (curr as usize) {
            size += (*curr).size;
            (*curr).next
        } else {
            curr
        };

        // Coalesce backward with `prev` if immediately contiguous.
        if !prev.is_null() && (prev as usize).saturating_add((*prev).size) == addr {
            (*prev).size += size;
            (*prev).next = next;
        } else {
            let block = addr as *mut FreeBlock;
            ptr::write(block, FreeBlock { size, next });
            if prev.is_null() {
                self.free_head = block;
            } else {
                (*prev).next = block;
            }
        }
    }

    /// Allocates a raw aligned block `[aligned_start .. aligned_start + size)` from the
    /// coalescing free list (used for aligned 4 KiB / 8 KiB slab pages).
    unsafe fn alloc_raw_aligned(&mut self, size: usize, align: usize) -> Option<usize> {
        let req_size = align_up_usize(size, MIN_ALIGN);
        let req_align = align.max(MIN_ALIGN);

        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut curr: *mut FreeBlock = self.free_head;

        while !curr.is_null() {
            let block_start = curr as usize;
            let block_size = (*curr).size;
            let block_end = block_start.checked_add(block_size)?;
            let next_block = (*curr).next;

            if let Some(aligned_start) = checked_align_up_usize(block_start, req_align) {
                if let Some(alloc_end) = aligned_start.checked_add(req_size) {
                    if alloc_end <= block_end {
                        let prefix_len = aligned_start - block_start;
                        let suffix_len = block_end - alloc_end;

                        let after_chunk = if suffix_len > 0 {
                            debug_assert!(suffix_len >= core::mem::size_of::<FreeBlock>());
                            let suffix_ptr = alloc_end as *mut FreeBlock;
                            ptr::write(
                                suffix_ptr,
                                FreeBlock {
                                    size: suffix_len,
                                    next: next_block,
                                },
                            );
                            suffix_ptr
                        } else {
                            next_block
                        };

                        if prefix_len > 0 {
                            debug_assert!(prefix_len >= core::mem::size_of::<FreeBlock>());
                            (*curr).size = prefix_len;
                            (*curr).next = after_chunk;
                        } else if prev.is_null() {
                            self.free_head = after_chunk;
                        } else {
                            (*prev).next = after_chunk;
                        }

                        return Some(aligned_start);
                    }
                }
            }

            prev = curr;
            curr = next_block;
        }

        None
    }

    /// Allocates a large user block with a 16-byte [`LargeHeader`] immediately preceding the
    /// returned pointer.
    unsafe fn alloc_large(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let eff_align = layout.align().max(MIN_ALIGN);
        let req_size = checked_align_up_usize(layout.size().max(1), MIN_ALIGN)?;
        let hdr_size = core::mem::size_of::<LargeHeader>();
        debug_assert_eq!(hdr_size, MIN_ALIGN);

        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut curr: *mut FreeBlock = self.free_head;

        while !curr.is_null() {
            let block_start = curr as usize;
            let block_size = (*curr).size;
            let block_end = block_start.checked_add(block_size)?;
            let next_block = (*curr).next;

            let min_user = block_start.checked_add(hdr_size)?;
            if let Some(user_addr) = checked_align_up_usize(min_user, eff_align) {
                let header_addr = user_addr - hdr_size;
                if let Some(alloc_end) = user_addr.checked_add(req_size) {
                    if alloc_end <= block_end {
                    let prefix_len = header_addr - block_start;
                    let suffix_len = block_end - alloc_end;

                    let after_chunk = if suffix_len > 0 {
                        debug_assert!(suffix_len >= core::mem::size_of::<FreeBlock>());
                        let suffix_ptr = alloc_end as *mut FreeBlock;
                        ptr::write(
                            suffix_ptr,
                            FreeBlock {
                                size: suffix_len,
                                next: next_block,
                            },
                        );
                        suffix_ptr
                    } else {
                        next_block
                    };

                    if prefix_len > 0 {
                        debug_assert!(prefix_len >= core::mem::size_of::<FreeBlock>());
                        (*curr).size = prefix_len;
                        (*curr).next = after_chunk;
                    } else if prev.is_null() {
                        self.free_head = after_chunk;
                    } else {
                        (*prev).next = after_chunk;
                    }

                    let total_chunk = alloc_end - header_addr;
                    ptr::write(
                        header_addr as *mut LargeHeader,
                        LargeHeader {
                            base: header_addr,
                            total_size: total_chunk,
                        },
                    );

                    self.used_bytes += total_chunk;
                    if self.used_bytes > self.peak_used_bytes {
                        self.peak_used_bytes = self.used_bytes;
                    }
                    self.alloc_count += 1;

                    return NonNull::new(user_addr as *mut u8);
                    }
                }
            }

            prev = curr;
            curr = next_block;
        }

        None
    }

    unsafe fn dealloc_large(&mut self, ptr: *mut u8) {
        let hdr_size = core::mem::size_of::<LargeHeader>();
        let hdr_ptr = (ptr as usize - hdr_size) as *const LargeHeader;
        let hdr = ptr::read(hdr_ptr);
        self.used_bytes = self.used_bytes.saturating_sub(hdr.total_size);
        self.dealloc_count += 1;
        self.free_raw(hdr.base, hdr.total_size);
    }

    unsafe fn link_partial_slab(&mut self, class_idx: usize, slab: *mut SlabHeader) {
        let head = self.partial_slabs[class_idx];
        (*slab).prev = ptr::null_mut();
        (*slab).next = head;
        (*slab).in_partial_list = true;
        if !head.is_null() {
            (*head).prev = slab;
        }
        self.partial_slabs[class_idx] = slab;
    }

    unsafe fn unlink_partial_slab(&mut self, class_idx: usize, slab: *mut SlabHeader) {
        let prev = (*slab).prev;
        let next = (*slab).next;
        if !prev.is_null() {
            (*prev).next = next;
        } else {
            self.partial_slabs[class_idx] = next;
        }
        if !next.is_null() {
            (*next).prev = prev;
        }
        (*slab).prev = ptr::null_mut();
        (*slab).next = ptr::null_mut();
        (*slab).in_partial_list = false;
    }

    /// Reclaims all completely empty cached slabs across every size class back into the
    /// coalescing free list so large allocations or other slab classes can reuse the space.
    unsafe fn reclaim_all_empty_slabs(&mut self) -> usize {
        let mut reclaimed = 0usize;
        for class_idx in 0..NUM_SLAB_CLASSES {
            let page_size = slab_page_size(class_idx);
            let mut cur = self.partial_slabs[class_idx];
            while !cur.is_null() {
                let next = (*cur).next;
                if (*cur).used_slots == 0 {
                    self.unlink_partial_slab(class_idx, cur);
                    self.empty_slab_counts[class_idx] =
                        self.empty_slab_counts[class_idx].saturating_sub(1);
                    self.slab_backed_bytes = self.slab_backed_bytes.saturating_sub(page_size);
                    self.free_raw(cur as usize, page_size);
                    reclaimed += page_size;
                }
                cur = next;
            }
        }
        reclaimed
    }

    /// Allocates and initializes a fresh aligned slab page for `class_idx`.
    unsafe fn grow_slab(&mut self, class_idx: usize) -> Option<*mut SlabHeader> {
        let page_size = slab_page_size(class_idx);
        let slot_size = SLAB_CLASS_SIZES[class_idx];

        let base = match self.alloc_raw_aligned(page_size, page_size) {
            Some(addr) => addr,
            None => {
                if self.reclaim_all_empty_slabs() == 0 {
                    return None;
                }
                self.alloc_raw_aligned(page_size, page_size)?
            }
        };

        let first_slot_off = align_up_usize(core::mem::size_of::<SlabHeader>(), slot_size);
        let total_slots = (page_size - first_slot_off) / slot_size;
        debug_assert!(total_slots > 0 && total_slots <= u16::MAX as usize);

        // Link slots in ascending address order for spatial locality.
        let mut free_head: *mut SlabNode = ptr::null_mut();
        for i in (0..total_slots).rev() {
            let slot_ptr = (base + first_slot_off + i * slot_size) as *mut SlabNode;
            ptr::write(slot_ptr, SlabNode { next: free_head });
            free_head = slot_ptr;
        }

        let slab = base as *mut SlabHeader;
        ptr::write(
            slab,
            SlabHeader {
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
                free_head,
                used_slots: 0,
                total_slots: total_slots as u16,
                class_idx: class_idx as u8,
                in_partial_list: false,
                _pad: [0; 2],
                magic: SLAB_MAGIC,
            },
        );

        self.slab_backed_bytes += page_size;
        self.link_partial_slab(class_idx, slab);
        // Count newly created slab as empty until the caller pops its first slot.
        self.empty_slab_counts[class_idx] += 1;
        Some(slab)
    }

    unsafe fn alloc_slab(&mut self, class_idx: usize) -> Option<NonNull<u8>> {
        let slab = if !self.partial_slabs[class_idx].is_null() {
            self.partial_slabs[class_idx]
        } else {
            self.grow_slab(class_idx)?
        };

        let node = (*slab).free_head;
        debug_assert!(!node.is_null());

        if (*slab).used_slots == 0 {
            self.empty_slab_counts[class_idx] = self.empty_slab_counts[class_idx].saturating_sub(1);
        }

        (*slab).free_head = (*node).next;
        (*slab).used_slots += 1;

        if (*slab).free_head.is_null() {
            // Slab is now full; remove from partial list so future allocations skip it in O(1).
            self.unlink_partial_slab(class_idx, slab);
        }

        let slot_size = SLAB_CLASS_SIZES[class_idx];
        self.used_bytes += slot_size;
        if self.used_bytes > self.peak_used_bytes {
            self.peak_used_bytes = self.used_bytes;
        }
        self.alloc_count += 1;

        NonNull::new(node as *mut u8)
    }

    unsafe fn dealloc_slab(&mut self, ptr: *mut u8, class_idx: usize) {
        let page_size = slab_page_size(class_idx);
        let slab_base = (ptr as usize) & !(page_size - 1);
        let slab = slab_base as *mut SlabHeader;

        debug_assert_eq!((*slab).magic, SLAB_MAGIC);
        debug_assert_eq!((*slab).class_idx as usize, class_idx);
        debug_assert!((*slab).used_slots > 0);

        let node = ptr as *mut SlabNode;
        ptr::write(
            node,
            SlabNode {
                next: (*slab).free_head,
            },
        );
        (*slab).free_head = node;
        (*slab).used_slots -= 1;

        if !(*slab).in_partial_list {
            self.link_partial_slab(class_idx, slab);
        }

        let slot_size = SLAB_CLASS_SIZES[class_idx];
        self.used_bytes = self.used_bytes.saturating_sub(slot_size);
        self.dealloc_count += 1;

        if (*slab).used_slots == 0 {
            if self.empty_slab_counts[class_idx] >= 1 {
                // Keep at most 1 empty slab per class for hysteresis; return extras immediately.
                self.unlink_partial_slab(class_idx, slab);
                self.slab_backed_bytes = self.slab_backed_bytes.saturating_sub(page_size);
                self.free_raw(slab_base, page_size);
            } else {
                self.empty_slab_counts[class_idx] += 1;
            }
        }
    }

    unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return layout.align() as *mut u8;
        }

        if let Some(class_idx) = slab_class_for_layout(layout) {
            return match self.alloc_slab(class_idx) {
                Some(p) => p.as_ptr(),
                None => ptr::null_mut(),
            };
        }

        if let Some(p) = self.alloc_large(layout) {
            return p.as_ptr();
        }

        // Memory pressure fallback: flush any empty cached slabs back to the coalescing free list.
        if self.reclaim_all_empty_slabs() > 0 {
            if let Some(p) = self.alloc_large(layout) {
                return p.as_ptr();
            }
        }

        ptr::null_mut()
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() || layout.size() == 0 {
            return;
        }

        if let Some(class_idx) = slab_class_for_layout(layout) {
            self.dealloc_slab(ptr, class_idx);
        } else {
            self.dealloc_large(ptr);
        }
    }

    fn stats(&self) -> (usize, usize) {
        (self.used_bytes, self.total_bytes)
    }

    unsafe fn detailed_stats(&self) -> HeapDetailedStats {
        let mut free_list_blocks = 0usize;
        let mut largest_free_block = 0usize;
        let mut cur = self.free_head;
        while !cur.is_null() {
            free_list_blocks += 1;
            let sz = (*cur).size;
            if sz > largest_free_block {
                largest_free_block = sz;
            }
            cur = (*cur).next;
        }
        HeapDetailedStats {
            used_bytes: self.used_bytes,
            total_bytes: self.total_bytes,
            peak_used_bytes: self.peak_used_bytes,
            slab_backed_bytes: self.slab_backed_bytes,
            free_list_blocks,
            largest_free_block,
            alloc_count: self.alloc_count,
            dealloc_count: self.dealloc_count,
        }
    }
}

/// SMP-safe segregated slab + coalescing free-list heap allocator protected by [`SpinLock`].
///
/// Ready for direct use as `#[global_allocator]`:
/// ```ignore
/// #[global_allocator]
/// static ALLOCATOR: AstralisAllocator = AstralisAllocator::new();
/// ```
pub struct LockedLinkedListSlabHeap {
    inner: SpinLock<SlabHeap>,
}

/// Canonical kernel global allocator alias for Astralis OS.
pub type AstralisAllocator = LockedLinkedListSlabHeap;

impl LockedLinkedListSlabHeap {
    /// Creates an empty, uninitialized allocator suitable for `static` declaration.
    pub const fn new() -> Self {
        Self {
            inner: SpinLock::new(SlabHeap::new()),
        }
    }

    /// Initializes the heap over the contiguous virtual address range `[heap_start, heap_start + heap_size)`.
    ///
    /// # Safety
    /// - The region `[heap_start, heap_start + heap_size)` must be mapped, readable, writable,
    ///   and exclusively owned by this allocator for the remainder of its lifetime.
    /// - Must not be called while live allocations exist from a prior initialization.
    pub unsafe fn init(&self, heap_start: usize, heap_size: usize) {
        self.inner.lock().init(heap_start, heap_size);
    }

    /// Adds another contiguous virtual memory region to an existing heap (for dynamic heap growth).
    ///
    /// # Safety
    /// The region `[start, start + size)` must be mapped, readable, writable, non-overlapping with
    /// any previously added region, and exclusively owned by this allocator.
    pub unsafe fn add_region(&self, start: usize, size: usize) {
        self.inner.lock().add_region(start, size);
    }

    /// Returns `(used_bytes, total_bytes)` for real-time Task Manager memory telemetry.
    pub fn heap_stats(&self) -> (usize, usize) {
        self.inner.lock().stats()
    }

    /// Returns extended internal metrics (peak usage, slab capacity, free-list fragmentation).
    pub fn detailed_stats(&self) -> HeapDetailedStats {
        let guard = self.inner.lock();
        // Safety: lock guarantees exclusive access to free list pointers.
        unsafe { guard.detailed_stats() }
    }

    /// Explicitly reclaims all completely empty cached slabs back to the coalescing free list,
    /// returning the number of bytes reclaimed.
    pub fn reclaim_empty_slabs(&self) -> usize {
        let mut guard = self.inner.lock();
        // Safety: lock guarantees exclusive access.
        unsafe { guard.reclaim_all_empty_slabs() }
    }

    /// Registers this `'static` allocator instance as the global telemetry source queried by
    /// [`heap_stats()`] and [`crate::memory_stats()`].
    pub fn register_as_global_stats_source(&'static self) {
        GLOBAL_HEAP_STATS_PTR.store(
            self as *const Self as *mut Self,
            Ordering::Release,
        );
    }
}

impl Default for LockedLinkedListSlabHeap {
    fn default() -> Self {
        Self::new()
    }
}

unsafe impl GlobalAlloc for LockedLinkedListSlabHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.inner.lock().alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.inner.lock().dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size == 0 {
            self.dealloc(ptr, layout);
            return layout.align() as *mut u8;
        }
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return ptr::null_mut();
        };

        // Fast path: if old and new sizes map to the exact same slab size class, keep in place!
        if let (Some(old_c), Some(new_c)) = (
            slab_class_for_layout(layout),
            slab_class_for_layout(new_layout),
        ) {
            if old_c == new_c && layout.size() > 0 {
                return ptr;
            }
        }

        let new_ptr = self.alloc(new_layout);
        if !new_ptr.is_null() {
            if layout.size() > 0 && !ptr.is_null() {
                ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
            }
            self.dealloc(ptr, layout);
        }
        new_ptr
    }
}

// ============================================================================
// Global Heap Telemetry Hook (for Task Manager / `crate::memory_stats`)
// ============================================================================

static GLOBAL_HEAP_STATS_PTR: AtomicPtr<LockedLinkedListSlabHeap> =
    AtomicPtr::new(ptr::null_mut());

/// Returns `(used_bytes, total_bytes)` from the registered global [`AstralisAllocator`]
/// (or `(0, 0)` if no global allocator has registered yet).
pub fn heap_stats() -> (usize, usize) {
    let ptr = GLOBAL_HEAP_STATS_PTR.load(Ordering::Acquire);
    if ptr.is_null() {
        (0, 0)
    } else {
        // Safety: only `'static` `AstralisAllocator` references can be stored here.
        unsafe { (*ptr).heap_stats() }
    }
}
