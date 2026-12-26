//! Astralis OS Physical & Virtual Memory Management and SMBIOS Hardware Telemetry.
//!
//! Zero external dependencies, `#![cfg_attr(not(test), no_std)]` compatible for both bare-metal
//! `x86_64-unknown-none` and Linux host unit tests.
//!
//! Subsystems:
//! - [`frame`]: 64-bit Physical Frame, Buddy, and Contiguous Aligned DMA Allocator (>4 GiB RAM).
//! - [`paging`]: 4-level x86-64 Page Table Manager (4 KiB / 2 MiB, huge-page splitting, MMIO UC,
//!   PAT Write-Combining framebuffer mapping matching `kernel-arch`, per-process user PML4).
//! - [`heap`]: `#[global_allocator]`-ready [`AstralisAllocator`] (`LockedLinkedListSlabHeap`)
//!   with 16B..2048B segregated slab caches + address-ordered coalescing large free list.
//! - [`smbios`]: SMBIOS 2.x (`_SM_`) & 3.x (`_SM3_`) DMI parser for BIOS/UEFI, System/Hypervisor,
//!   Baseboard, Memory Array (Type 16), and DDR3/DDR3L/DDR4/LPDDR4/DDR5/LPDDR5 DIMMs (Type 17).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod frame;
pub mod heap;
pub mod paging;
pub mod smbios;

pub use astralis_abi::{MemoryDimmInfo, MemoryKind, MemoryRegion, MemoryStats};
pub use frame::{
    align_down, align_up, alloc_contiguous, alloc_contiguous_below, alloc_frame,
    alloc_frame_zeroed, alloc_order, frame_stats, free_contiguous, free_frame, free_order,
    init_global_from_boot_info, init_global_from_regions, FrameAllocError, FrameAllocator,
    FrameSource, FrameStats, FRAME_ALLOCATOR, HUGE_PAGE_SHIFT, HUGE_PAGE_SIZE, HUGE_PAGE_SIZE_U64,
    MAX_BUDDY_ORDER, MIN_SAFE_PHYS_ADDR, PAGE_SHIFT, PAGE_SIZE, PAGE_SIZE_U64,
};
pub use heap::{
    heap_stats, AstralisAllocator, HeapDetailedStats, LockedLinkedListSlabHeap, NUM_SLAB_CLASSES,
    SLAB_CLASS_SIZES,
};
pub use paging::{
    flush_tlb_all, hhdm_offset, hhdm_virt_to_phys, init_hhdm, init_kernel_page_table, invlpg,
    is_canonical, map_framebuffer_wc, map_mmio, page_indices, phys_to_virt, phys_to_virt_ptr,
    read_cr3, virt_to_phys, write_cr3, MapError, PageFlags, PageSize, PageTable, PageTableMapper,
    Translation, KERNEL_PAGE_TABLE, PAT_INDEX_UC, PAT_INDEX_UC_MINUS, PAT_INDEX_WB, PAT_INDEX_WC,
    PAT_INDEX_WC_ALT, PAT_INDEX_WP, PAT_INDEX_WT,
};
pub use smbios::{
    decode_memory_type, parse_entry_point, parse_table, parse_table_raw, BaseboardInfo, BiosInfo,
    MemoryArrayInfo, SmbiosEntryPoint, SmbiosInfo, SystemInfo,
};

/// Returns combined real-time physical RAM + kernel heap metrics in [`astralis_abi::MemoryStats`]
/// format for Task Manager, `free`, and system telemetry.
pub fn memory_stats() -> MemoryStats {
    let f = frame::frame_stats();
    let (heap_used, heap_total) = heap::heap_stats();
    MemoryStats {
        total_bytes: f.total_bytes,
        usable_bytes: f.usable_bytes,
        used_bytes: f.used_bytes,
        free_bytes: f.free_bytes,
        kernel_heap_used: heap_used as u64,
        kernel_heap_total: heap_total as u64,
        page_size: PAGE_SIZE_U64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::alloc::{GlobalAlloc, Layout};
    use alloc::vec;
    use alloc::vec::Vec;
    use astralis_abi::DEFAULT_HHDM_OFFSET;

    /// Helper creating an aligned simulated physical RAM buffer (`align >= 2 MiB` so physical
    /// offsets inside the buffer satisfy real 4 KiB / 2 MiB alignment requirements).
    struct SimulatedRam {
        _backing: Vec<u8>,
        base_ptr: *mut u8,
        size: usize,
    }

    impl SimulatedRam {
        fn new_filled(size: usize, fill_byte: u8) -> Self {
            let align = HUGE_PAGE_SIZE;
            let mut backing = vec![fill_byte; size + align];
            let raw = backing.as_mut_ptr() as usize;
            let aligned = (raw + align - 1) & !(align - 1);
            Self {
                _backing: backing,
                base_ptr: aligned as *mut u8,
                size,
            }
        }

        fn base_addr(&self) -> u64 {
            self.base_ptr as u64
        }

        fn slice(&self, phys: u64, len: usize) -> &[u8] {
            assert!((phys as usize) + len <= self.size);
            unsafe { core::slice::from_raw_parts(self.base_ptr.add(phys as usize), len) }
        }
    }

    // ========================================================================
    // 1. Frame Allocator Tests
    // ========================================================================

    #[test]
    fn frame_allocator_64bit_above_4gib_and_stats() {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;

        // Simulated 8 GiB system with low 1 MiB usable (must be clamped), PCI hole 3..4 GiB,
        // overlapping KernelAndModules region, and 4 GiB RAM above the 4 GiB boundary!
        let regions = [
            MemoryRegion::new(0x0000_0000, 640 * 1024, MemoryKind::Usable), // < 1 MiB -> clamped
            MemoryRegion::new(0x0010_0000, 255 * MIB, MemoryKind::Usable),
            MemoryRegion::new(0x0020_0000, 4 * MIB, MemoryKind::KernelAndModules), // overlaps Usable!
            MemoryRegion::new(0xC000_0000, 256 * MIB, MemoryKind::Framebuffer),    // PCI MMIO hole
            MemoryRegion::new(0x1_0000_0000, 128 * MIB, MemoryKind::Usable),       // > 4 GiB RAM!
            MemoryRegion::new(0x2_0000_0000, 64 * MIB, MemoryKind::Usable),        // 8 GiB physical addr!
        ];

        let mut alloc = FrameAllocator::new();
        alloc
            .init_unmapped(&regions, MIN_SAFE_PHYS_ADDR)
            .expect("64-bit multi-zone init should succeed");

        // Expect 4 zones: [1M..2M), [6M..256M), [4G..4G+128M), [8G..8G+64M).
        assert_eq!(alloc.zone_count(), 4);
        assert_eq!(alloc.used_bytes() + alloc.free_bytes(), alloc.total_bytes());

        // Kernel range [0x20_0000 .. 0x60_0000) must NOT be inside any managed zone.
        assert_eq!(alloc.is_frame_allocated(0x20_0000), None);
        assert_eq!(alloc.is_frame_allocated(0x5F_F000), None);
        // Low <1 MiB must NOT be managed.
        assert_eq!(alloc.is_frame_allocated(0x8000), None);

        let initial_free = alloc.free_bytes();
        let initial_used = alloc.used_bytes();

        // Allocate single frames and verify accounting + uniqueness.
        let mut frames = Vec::new();
        for _ in 0..300 {
            let f = alloc.alloc_frame().expect("frame alloc should succeed");
            assert_eq!(f & 0xFFF, 0);
            assert!(f >= MIN_SAFE_PHYS_ADDR);
            assert!(f < 0x20_0000 || f >= 0x60_0000, "must never hand out kernel frames");
            assert_eq!(alloc.is_frame_allocated(f), Some(true));
            frames.push(f);
        }
        assert_eq!(alloc.free_bytes(), initial_free - 300 * PAGE_SIZE_U64);
        assert_eq!(alloc.used_bytes(), initial_used + 300 * PAGE_SIZE_U64);
        assert_eq!(alloc.used_bytes() + alloc.free_bytes(), alloc.total_bytes());

        // Allocate a huge block that must come from high >4 GiB memory if we exhaust or request big.
        let high_dma = alloc
            .alloc_contiguous(32 * 256, 512) // 32 MiB, 2 MiB aligned
            .expect("32 MiB contiguous alloc should succeed");
        assert_eq!(high_dma % HUGE_PAGE_SIZE_U64, 0);
        assert_eq!(
            alloc.free_contiguous(high_dma, 32 * 256),
            32 * 256
        );

        // Free single frames + verify double-free guard.
        for &f in &frames {
            assert!(alloc.free_frame(f));
            assert!(!alloc.free_frame(f), "double-free must return false");
        }
        assert_eq!(alloc.free_bytes(), initial_free);
        assert_eq!(alloc.used_bytes(), initial_used);

        // Verify explicit allocation above 4 GiB by allocating directly from high-only map.
        let high_only = [MemoryRegion::new(4 * GIB, 64 * MIB, MemoryKind::Usable)];
        let mut high_alloc = FrameAllocator::new();
        high_alloc.init_unmapped(&high_only, MIN_SAFE_PHYS_ADDR).unwrap();
        let f_hi = high_alloc.alloc_frame().unwrap();
        assert!(f_hi >= 4 * GIB);
        assert!(high_alloc.alloc_contiguous_below(1, 1, 4 * GIB).is_none());
        let dma_hi = high_alloc.alloc_contiguous(16, 16).unwrap();
        assert!(dma_hi >= 4 * GIB);
        assert_eq!(dma_hi % (16 * PAGE_SIZE_U64), 0);
        assert_eq!(high_alloc.free_contiguous(dma_hi, 16), 16);
    }

    #[test]
    fn frame_allocator_contiguous_dma_alignment_and_zeroing() {
        // 16 MiB simulated physical RAM pre-filled with 0xAA poison bytes!
        let ram = SimulatedRam::new_filled(16 * 1024 * 1024, 0xAA);
        let regions = [MemoryRegion::new(0, 16 * 1024 * 1024, MemoryKind::Usable)];

        let mut alloc = FrameAllocator::new();
        unsafe {
            alloc
                .init_from_regions_mapped_with_min(&regions, ram.base_addr(), 0)
                .expect("mapped init should succeed");
        }

        // Metadata frame at physical 0 must be protected against freeing.
        assert!(alloc.metadata_bytes() >= PAGE_SIZE_U64);
        assert!(!alloc.free_frame(0), "allocator bitmap frame must never be freed");

        let free_start = alloc.free_bytes();

        // Fragment low frames slightly so alignment logic must genuinely skip unaligned runs.
        let f1 = alloc.alloc_frame().unwrap();
        let f2 = alloc.alloc_frame_zeroed().unwrap();
        assert!(ram.slice(f2, PAGE_SIZE).iter().all(|&b| b == 0));

        // 4 frames aligned to 4 pages (16 KiB aligned, e.g. xHCI ring / AHCI command list).
        let dma4 = alloc.alloc_contiguous(4, 4).unwrap();
        assert_eq!(dma4 % (4 * PAGE_SIZE_U64), 0);
        assert!(ram.slice(dma4, 4 * PAGE_SIZE).iter().all(|&b| b == 0));

        // Non-power-of-two count (17 pages) aligned to 16 pages (64 KiB aligned).
        let dma17 = alloc.alloc_contiguous(17, 16).unwrap();
        assert_eq!(dma17 % (16 * PAGE_SIZE_U64), 0);
        assert!(ram.slice(dma17, 17 * PAGE_SIZE).iter().all(|&b| b == 0));

        // 2 MiB huge DMA buffer (512 pages aligned to 512 pages = 2 MiB).
        let dma2m = alloc.alloc_contiguous(512, 512).unwrap();
        assert_eq!(dma2m % HUGE_PAGE_SIZE_U64, 0);
        assert!(ram.slice(dma2m, HUGE_PAGE_SIZE).iter().all(|&b| b == 0));

        // Buddy power-of-two order 3 (32 KiB aligned) and order 9 (2 MiB aligned).
        let b3 = alloc.alloc_order(3).unwrap();
        assert_eq!(b3 % (8 * PAGE_SIZE_U64), 0);
        assert!(ram.slice(b3, 8 * PAGE_SIZE).iter().all(|&b| b == 0));

        let b9 = alloc.alloc_order(9).unwrap();
        assert_eq!(b9 % HUGE_PAGE_SIZE_U64, 0);
        assert!(ram.slice(b9, HUGE_PAGE_SIZE).iter().all(|&b| b == 0));

        // Free everything and confirm exact free-byte restoration.
        assert!(alloc.free_frame(f1));
        assert!(alloc.free_frame(f2));
        assert_eq!(alloc.free_contiguous(dma4, 4), 4);
        assert_eq!(alloc.free_contiguous(dma17, 17), 17);
        assert_eq!(alloc.free_contiguous(dma2m, 512), 512);
        assert!(alloc.free_order(b3, 3));
        assert!(alloc.free_order(b9, 9));
        // Misaligned buddy free must be rejected.
        assert!(!alloc.free_order(PAGE_SIZE_U64, 3));

        assert_eq!(alloc.free_bytes(), free_start);
    }

    // ========================================================================
    // 2. 4-Level x86-64 Paging Tests (Simulated Physical RAM)
    // ========================================================================

    #[test]
    fn paging_4k_2m_mmio_split_wc_and_user_spaces() {
        let ram = SimulatedRam::new_filled(8 * 1024 * 1024, 0x00);
        let regions = [MemoryRegion::new(0, 8 * 1024 * 1024, MemoryKind::Usable)];

        let mut frames = FrameAllocator::new();
        unsafe {
            frames
                .init_from_regions_mapped_with_min(&regions, ram.base_addr(), 0)
                .unwrap();
        }

        let pml4_phys = frames.alloc_frame_zeroed().unwrap();
        let mut mapper = unsafe {
            PageTableMapper::new_simulated(pml4_phys, DEFAULT_HHDM_OFFSET, ram.base_addr())
        };

        // 1. Canonical & alignment validation.
        assert!(!is_canonical(0x0000_8000_0000_0000));
        assert!(!is_canonical(0xFFFF_7FFF_FFFF_FFFF));
        assert!(is_canonical(0x0000_7FFF_FFFF_F000));
        assert!(is_canonical(DEFAULT_HHDM_OFFSET));
        assert_eq!(
            mapper.map_4k(0x0000_8000_0000_0000, 0x1000, PageFlags::KERNEL_DATA, &mut frames),
            Err(MapError::NonCanonicalAddress)
        );
        assert_eq!(
            mapper.map_4k(0xFFFF_FFFF_8000_0100, 0x1000, PageFlags::KERNEL_DATA, &mut frames),
            Err(MapError::UnalignedAddress)
        );

        // 2. Map 4 KiB kernel text + data pages and verify translation with intra-page offsets.
        let kcode_vaddr = 0xFFFF_FFFF_8000_0000u64;
        let kdata_vaddr = 0xFFFF_FFFF_8000_1000u64;
        mapper
            .map_4k(kcode_vaddr, 0x0020_0000, PageFlags::KERNEL_CODE, &mut frames)
            .unwrap();
        mapper
            .map_4k(kdata_vaddr, 0x0020_1000, PageFlags::KERNEL_DATA, &mut frames)
            .unwrap();
        assert_eq!(
            mapper.map_4k(kcode_vaddr, 0x0020_2000, PageFlags::KERNEL_CODE, &mut frames),
            Err(MapError::AlreadyMapped)
        );
        assert_eq!(mapper.translate_virt(kcode_vaddr + 0x345), Some(0x0020_0345));
        let kcode_t = mapper.translate_virt_detailed(kcode_vaddr).unwrap();
        assert_eq!(kcode_t.page_size, PageSize::Size4KiB);
        assert_eq!(kcode_t.pat_index, PAT_INDEX_WB);
        assert!(!kcode_t.flags.contains(PageFlags::NO_EXECUTE));
        assert!(!kcode_t.flags.contains(PageFlags::WRITABLE));

        let kdata_t = mapper.translate_virt_detailed(kdata_vaddr).unwrap();
        assert!(kdata_t.flags.contains(PageFlags::WRITABLE));
        assert!(kdata_t.flags.contains(PageFlags::NO_EXECUTE));

        // 3. Map bootloader-style 2 MiB WB HHDM huge pages at HHDM + 0x0020_0000 and HHDM + 0xE000_0000.
        let hhdm_2m_phys = 0x0020_0000u64;
        mapper
            .map_2m(
                DEFAULT_HHDM_OFFSET + hhdm_2m_phys,
                hhdm_2m_phys,
                PageFlags::KERNEL_DATA,
                &mut frames,
            )
            .unwrap();
        let huge_t = mapper
            .translate_virt_detailed(DEFAULT_HHDM_OFFSET + hhdm_2m_phys + 0x1A_BCDE)
            .unwrap();
        assert_eq!(huge_t.phys_addr, hhdm_2m_phys + 0x1A_BCDE);
        assert_eq!(huge_t.page_size, PageSize::Size2MiB);
        assert_eq!(huge_t.pat_index, PAT_INDEX_WB);

        // 4. map_mmio inside an existing 2 MiB huge page MUST split it into 512 x 4K PTEs!
        let mmio_phys = 0x0020_3040u64;
        let mmio_virt = mapper.map_mmio(mmio_phys, 8192, &mut frames).unwrap();
        assert_eq!(mmio_virt, DEFAULT_HHDM_OFFSET + mmio_phys);

        // Pages 0x20_3000, 0x20_4000, 0x20_5000 (spanning 0x20_3040..0x20_5040) must be UC!
        for off in [0x3000u64, 0x4000, 0x5000] {
            let t = mapper
                .translate_virt_detailed(DEFAULT_HHDM_OFFSET + hhdm_2m_phys + off)
                .unwrap();
            assert_eq!(t.phys_addr, hhdm_2m_phys + off);
            assert_eq!(t.page_size, PageSize::Size4KiB);
            assert_eq!(t.pat_index, PAT_INDEX_UC);
            assert!(t.flags.contains(PageFlags::NO_CACHE));
            assert!(t.flags.contains(PageFlags::WRITE_THROUGH));
            assert!(t.flags.contains(PageFlags::NO_EXECUTE));
        }
        // Sibling pages inside the split 2 MiB region must remain intact WB 4 KiB pages!
        let sib = mapper
            .translate_virt_detailed(DEFAULT_HHDM_OFFSET + hhdm_2m_phys + 0x1F_F000)
            .unwrap();
        assert_eq!(sib.phys_addr, hhdm_2m_phys + 0x1F_F000);
        assert_eq!(sib.page_size, PageSize::Size4KiB);
        assert_eq!(sib.pat_index, PAT_INDEX_WB);

        // 5. map_framebuffer_wc: 1280x800x32bpp = 4,096,000 bytes (1 x 2 MiB + 488 x 4 KiB tail).
        // Pre-map first 2 MiB as WB huge page to verify in-place upgrade WB -> WC!
        let fb_phys = 0xE000_0000u64;
        let fb_len = 1280 * 800 * 4;
        mapper
            .map_2m(
                DEFAULT_HHDM_OFFSET + fb_phys,
                fb_phys,
                PageFlags::KERNEL_DATA,
                &mut frames,
            )
            .unwrap();
        let fb_virt = mapper.map_framebuffer_wc(fb_phys, fb_len, &mut frames).unwrap();
        assert_eq!(fb_virt, DEFAULT_HHDM_OFFSET + fb_phys);

        // First 2 MiB chunk should be a 2 MiB huge page with PAT_INDEX_WC (1 = PWT)!
        let fb_head = mapper
            .translate_virt_detailed(fb_virt + 0x10_0000)
            .unwrap();
        assert_eq!(fb_head.phys_addr, fb_phys + 0x10_0000);
        assert_eq!(fb_head.page_size, PageSize::Size2MiB);
        assert_eq!(fb_head.pat_index, PAT_INDEX_WC);
        assert!(fb_head.flags.contains(PageFlags::WRITE_THROUGH));
        assert!(!fb_head.flags.contains(PageFlags::NO_CACHE));
        assert!(fb_head.flags.contains(PageFlags::NO_EXECUTE));

        // Tail 4 KiB page at end of framebuffer must also have PAT_INDEX_WC (1 = PWT)!
        let fb_tail = mapper
            .translate_virt_detailed(fb_virt + (fb_len as u64) - 4)
            .unwrap();
        assert_eq!(fb_tail.phys_addr, fb_phys + (fb_len as u64) - 4);
        assert_eq!(fb_tail.page_size, PageSize::Size4KiB);
        assert_eq!(fb_tail.pat_index, PAT_INDEX_WC);
        assert!(fb_tail.flags.contains(PageFlags::WRITE_THROUGH));
        assert!(!fb_tail.flags.contains(PageFlags::NO_CACHE));
        assert!(fb_tail.flags.contains(PageFlags::NO_EXECUTE));

        // Verify PAT helper encoding for alternate WC index 4 on both 4K (bit 7) and 2M (bit 12).
        let pat4_4k = PageFlags::from_pat_index(PAT_INDEX_WC_ALT, false);
        let pat4_2m = PageFlags::from_pat_index(PAT_INDEX_WC_ALT, true);
        assert!(pat4_4k.contains(PageFlags::PAT_4K));
        assert!(pat4_2m.contains(PageFlags::PAT_HUGE));
        assert_eq!(pat4_4k.decode_pat_index(false), PAT_INDEX_WC_ALT);
        assert_eq!(pat4_2m.decode_pat_index(true), PAT_INDEX_WC_ALT);

        // 6. Unmap 4 KiB and 2 MiB pages.
        assert_eq!(mapper.unmap_4k(kdata_vaddr), Ok(0x0020_1000));
        assert_eq!(mapper.translate_virt(kdata_vaddr), None);
        assert_eq!(mapper.unmap_4k(kdata_vaddr), Err(MapError::NotMapped));

        assert_eq!(mapper.unmap_2m(fb_virt), Ok(fb_phys));
        assert_eq!(mapper.translate_virt(fb_virt), None);

        // 7. Per-process isolated user address spaces cloning kernel upper half (256..512).
        let free_before_procs = frames.free_bytes();
        let mut proc_a = mapper.create_user_address_space(&mut frames).unwrap();
        let mut proc_b = mapper.create_user_address_space(&mut frames).unwrap();
        let user_va = 0x0000_0000_0040_0000u64;
        let phys_a = frames.alloc_frame_zeroed().unwrap();
        let phys_b = frames.alloc_frame_zeroed().unwrap();

        proc_a
            .map_4k(user_va, phys_a, PageFlags::USER_DATA, &mut frames)
            .unwrap();
        proc_b
            .map_4k(user_va, phys_b, PageFlags::USER_DATA, &mut frames)
            .unwrap();

        // Both user spaces share the kernel upper half, while user lower half is strictly isolated.
        assert_eq!(proc_a.translate_virt(kcode_vaddr), Some(0x0020_0000));
        assert_eq!(proc_b.translate_virt(kcode_vaddr), Some(0x0020_0000));
        assert_eq!(proc_a.translate_virt(user_va + 8), Some(phys_a + 8));
        assert_eq!(proc_b.translate_virt(user_va + 8), Some(phys_b + 8));
        assert_eq!(mapper.translate_virt(user_va), None);

        // Destroy both user address spaces and verify all lower-half tables + leaf frames return!
        proc_a.destroy_user_address_space(&mut frames, true);
        proc_b.destroy_user_address_space(&mut frames, true);
        assert_eq!(frames.free_bytes(), free_before_procs);
        // Kernel upper half must remain completely intact!
        assert_eq!(mapper.translate_virt(kcode_vaddr), Some(0x0020_0000));
    }

    #[test]
    fn paging_hhdm_helpers_roundtrip() {
        init_hhdm(DEFAULT_HHDM_OFFSET);
        assert_eq!(hhdm_offset(), DEFAULT_HHDM_OFFSET);
        assert_eq!(phys_to_virt(0x1234_5000), DEFAULT_HHDM_OFFSET + 0x1234_5000);
        assert_eq!(
            hhdm_virt_to_phys(DEFAULT_HHDM_OFFSET + 0x1234_5000),
            Some(0x1234_5000)
        );
        assert_eq!(hhdm_virt_to_phys(0x0000_0000_0040_0000), None);
        assert_eq!(hhdm_virt_to_phys(0xFFFF_FFFF_8000_0000), None);
    }

    // ========================================================================
    // 3. Kernel Heap Allocator Stress Tests (Slabs + Coalescing + Realloc)
    // ========================================================================

    #[test]
    fn heap_slab_large_coalescing_reclaim_and_realloc_stress() {
        // 512 KiB aligned backing arena for isolated allocator test.
        let arena = SimulatedRam::new_filled(512 * 1024, 0x00);
        let heap = AstralisAllocator::new();
        unsafe {
            heap.init(arena.base_addr() as usize, 512 * 1024);
        }

        let (used0, total0) = heap.heap_stats();
        assert_eq!(used0, 0);
        assert_eq!(total0, 512 * 1024);

        // 1. Exercise ALL 8 slab classes (16B .. 2048B) and verify alignment + data isolation.
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        for (i, &sz) in SLAB_CLASS_SIZES.iter().enumerate() {
            for k in 0..24usize {
                let req = sz.saturating_sub(k % 5).max(1);
                let align = (1usize << (k % 5)).min(sz);
                let layout = Layout::from_size_align(req, align).unwrap();
                let ptr = unsafe { heap.alloc(layout) };
                assert!(!ptr.is_null(), "slab alloc failed for size={req} align={align}");
                assert_eq!((ptr as usize) % align, 0);
                let pattern = ((i * 31 + k) & 0xFF) as u8;
                unsafe {
                    core::ptr::write_bytes(ptr, pattern, req);
                }
                live.push((ptr, layout, pattern));
            }
        }

        // Verify zero overlap / zero corruption across all live slab slots.
        for &(ptr, layout, pattern) in &live {
            let slice = unsafe { core::slice::from_raw_parts(ptr, layout.size()) };
            assert!(slice.iter().all(|&b| b == pattern));
        }
        assert!(heap.heap_stats().0 > 0);

        // Free all slab slots.
        for (ptr, layout, _) in live.drain(..) {
            unsafe { heap.dealloc(ptr, layout) };
        }
        assert_eq!(heap.heap_stats().0, 0);

        // 2. Test automatic empty slab reclamation under large allocation pressure!
        let big_layout = Layout::from_size_align(460 * 1024, 4096).unwrap();
        let big_ptr = unsafe { heap.alloc(big_layout) };
        assert!(
            !big_ptr.is_null(),
            "empty slabs should automatically reclaim and coalesce for a 460 KiB large alloc"
        );
        assert_eq!((big_ptr as usize) % 4096, 0);
        unsafe {
            core::ptr::write_bytes(big_ptr, 0x5A, 460 * 1024);
            heap.dealloc(big_ptr, big_layout);
        }
        assert_eq!(heap.heap_stats().0, 0);
        let dstats = heap.detailed_stats();
        assert_eq!(dstats.free_list_blocks, 1, "entire heap must coalesce into 1 block");
        assert_eq!(dstats.largest_free_block, 512 * 1024);

        // 3. Large allocations with checkerboard freeing -> verify bi-directional coalescing.
        let mut large_ptrs = Vec::new();
        for idx in 0..8usize {
            let l = Layout::from_size_align(16 * 1024, if idx % 2 == 0 { 4096 } else { 64 }).unwrap();
            let p = unsafe { heap.alloc(l) };
            assert!(!p.is_null());
            assert_eq!((p as usize) % l.align(), 0);
            unsafe { core::ptr::write_bytes(p, (idx + 1) as u8, l.size()) };
            large_ptrs.push((p, l, (idx + 1) as u8));
        }
        // Free evens first, then odds (exercises left+right three-way merge).
        for idx in (0..8).step_by(2) {
            let (p, l, pat) = large_ptrs[idx];
            assert!(unsafe { core::slice::from_raw_parts(p, l.size()) }.iter().all(|&b| b == pat));
            unsafe { heap.dealloc(p, l) };
        }
        for idx in (1..8).step_by(2) {
            let (p, l, pat) = large_ptrs[idx];
            assert!(unsafe { core::slice::from_raw_parts(p, l.size()) }.iter().all(|&b| b == pat));
            unsafe { heap.dealloc(p, l) };
        }
        assert_eq!(heap.heap_stats().0, 0);
        assert_eq!(heap.detailed_stats().free_list_blocks, 1);

        // 4. Realloc: same-class in-place O(1) AND cross-class small <-> large data preservation!
        let l1 = Layout::from_size_align(20, 8).unwrap();
        let p1 = unsafe { heap.alloc(l1) };
        assert!(!p1.is_null());
        unsafe {
            for i in 0..20u8 {
                *p1.add(i as usize) = i.wrapping_add(0x10);
            }
        }
        // Same 32B slab class: 20 -> 30 bytes must reuse exact same pointer in-place!
        let p2 = unsafe { heap.realloc(p1, l1, 30) };
        assert_eq!(p2, p1, "same-class realloc should be O(1) in-place");
        let l2 = Layout::from_size_align(30, 8).unwrap();
        // Grow into large free-list allocation (6000 bytes).
        let p3 = unsafe { heap.realloc(p2, l2, 6000) };
        assert!(!p3.is_null());
        for i in 0..20u8 {
            assert_eq!(unsafe { *p3.add(i as usize) }, i.wrapping_add(0x10));
        }
        // Shrink back down into 64B slab class (48 bytes).
        let l3 = Layout::from_size_align(6000, 8).unwrap();
        let p4 = unsafe { heap.realloc(p3, l3, 48) };
        assert!(!p4.is_null());
        for i in 0..20u8 {
            assert_eq!(unsafe { *p4.add(i as usize) }, i.wrapping_add(0x10));
        }
        unsafe { heap.dealloc(p4, Layout::from_size_align(48, 8).unwrap()) };
        assert_eq!(heap.heap_stats().0, 0);

        // 5. Dynamic heap growth via add_region.
        let arena2 = SimulatedRam::new_filled(128 * 1024, 0x00);
        unsafe { heap.add_region(arena2.base_addr() as usize, 128 * 1024) };
        assert_eq!(heap.heap_stats().1, (512 + 128) * 1024);

        // 6. Deterministic pseudo-random mixed small+large stress test (1,500 ops).
        let mut rng: u64 = 0xA57A_1150_DEAD_BEEF;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut pool: Vec<(*mut u8, Layout, u8)> = Vec::new();
        for step in 0..1500usize {
            let r = next_u64();
            if pool.is_empty() || (pool.len() < 80 && (r & 1) == 0) {
                let size = match r % 10 {
                    0 => 8,
                    1 => 16,
                    2 => 31,
                    3 => 64,
                    4 => 120,
                    5 => 256,
                    6 => 700,
                    7 => 2000,
                    8 => 3500,
                    _ => 9000,
                };
                let align = 1usize << ((r >> 8) % 5);
                let layout = Layout::from_size_align(size, align).unwrap();
                let ptr = unsafe { heap.alloc(layout) };
                assert!(!ptr.is_null(), "stress alloc failed at step {step}");
                assert_eq!((ptr as usize) % align, 0);
                let tag = ((step * 7 + 3) & 0xFF) as u8;
                unsafe { core::ptr::write_bytes(ptr, tag, size) };
                pool.push((ptr, layout, tag));
            } else {
                let idx = (r as usize) % pool.len();
                let (ptr, layout, tag) = pool.swap_remove(idx);
                let slice = unsafe { core::slice::from_raw_parts(ptr, layout.size()) };
                assert!(slice.iter().all(|&b| b == tag), "memory corruption at step {step}");
                unsafe { heap.dealloc(ptr, layout) };
            }
        }
        for (ptr, layout, tag) in pool.drain(..) {
            let slice = unsafe { core::slice::from_raw_parts(ptr, layout.size()) };
            assert!(slice.iter().all(|&b| b == tag));
            unsafe { heap.dealloc(ptr, layout) };
        }
        heap.reclaim_empty_slabs();
        assert_eq!(heap.heap_stats().0, 0);
    }

    // ========================================================================
    // 4. SMBIOS 2.x & 3.x Binary Table Parser Tests (DDR3/DDR3L/DDR4/DDR5)
    // ========================================================================

    /// Helper appending an SMBIOS structure + NUL-terminated string table + double NUL.
    fn push_smbios_struct(buf: &mut Vec<u8>, struct_type: u8, handle: u16, body: &[u8], strings: &[&str]) {
        let total_formatted = 4 + body.len();
        buf.push(struct_type);
        buf.push(total_formatted as u8);
        buf.extend_from_slice(&handle.to_le_bytes());
        buf.extend_from_slice(body);

        if strings.is_empty() {
            buf.push(0);
            buf.push(0);
        } else {
            for s in strings {
                buf.extend_from_slice(s.as_bytes());
                buf.push(0);
            }
            buf.push(0);
        }
    }

    /// Helper building a checksum-valid SMBIOS 3.x (`_SM3_`) 24-byte Entry Point Structure.
    fn build_smbios3_eps(major: u8, minor: u8, table_addr: u64, table_len: u32) -> [u8; 24] {
        let mut eps = [0u8; 24];
        eps[0..5].copy_from_slice(b"_SM3_");
        eps[6] = 24;
        eps[7] = major;
        eps[8] = minor;
        eps[9] = 0; // docrev
        eps[10] = 1; // revision
        eps[12..16].copy_from_slice(&table_len.to_le_bytes());
        eps[16..24].copy_from_slice(&table_addr.to_le_bytes());
        let sum: u8 = eps.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        eps[5] = 0u8.wrapping_sub(sum);
        eps
    }

    /// Helper building a checksum-valid SMBIOS 2.x (`_SM_`) 31-byte Entry Point Structure.
    fn build_smbios2_eps(
        major: u8,
        minor: u8,
        table_addr: u32,
        table_len: u16,
        struct_count: u16,
    ) -> [u8; 31] {
        let mut eps = [0u8; 31];
        eps[0..4].copy_from_slice(b"_SM_");
        eps[5] = 31;
        eps[6] = major;
        eps[7] = minor;
        eps[8..10].copy_from_slice(&256u16.to_le_bytes()); // max struct size
        eps[16..21].copy_from_slice(b"_DMI_");
        eps[22..24].copy_from_slice(&table_len.to_le_bytes());
        eps[24..28].copy_from_slice(&table_addr.to_le_bytes());
        eps[28..30].copy_from_slice(&struct_count.to_le_bytes());
        eps[30] = (major << 4) | (minor & 0x0F);

        // Compute intermediate checksum first (bytes 16..31).
        let isum: u8 = eps[16..31].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        eps[21] = 0u8.wrapping_sub(isum);

        // Compute outer entry-point checksum (bytes 0..31).
        let sum: u8 = eps.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        eps[4] = 0u8.wrapping_sub(sum);
        eps
    }

    /// Builds a Type 17 formatted body (length 0x28 total -> 0x24 body bytes after 4B header).
    #[allow(clippy::too_many_arguments)]
    fn build_type17_body(
        raw_size: u16,
        dev_loc_idx: u8,
        bank_loc_idx: u8,
        mem_type: u8,
        rated_speed: u16,
        mfg_idx: u8,
        part_idx: u8,
        ext_size_mib: u32,
        configured_speed: u16,
        min_mv: u16,
        max_mv: u16,
        cfg_mv: u16,
    ) -> [u8; 0x24] {
        let mut b = [0u8; 0x24];
        // Offsets are shifted by -4 relative to full Type 17 struct header.
        b[0x0C - 4..0x0E - 4].copy_from_slice(&raw_size.to_le_bytes());
        b[0x10 - 4] = dev_loc_idx;
        b[0x11 - 4] = bank_loc_idx;
        b[0x12 - 4] = mem_type;
        b[0x15 - 4..0x17 - 4].copy_from_slice(&rated_speed.to_le_bytes());
        b[0x17 - 4] = mfg_idx;
        b[0x1A - 4] = part_idx;
        b[0x1C - 4..0x20 - 4].copy_from_slice(&ext_size_mib.to_le_bytes());
        b[0x20 - 4..0x22 - 4].copy_from_slice(&configured_speed.to_le_bytes());
        b[0x22 - 4..0x24 - 4].copy_from_slice(&min_mv.to_le_bytes());
        b[0x24 - 4..0x26 - 4].copy_from_slice(&max_mv.to_le_bytes());
        b[0x26 - 4..0x28 - 4].copy_from_slice(&cfg_mv.to_le_bytes());
        b
    }

    #[test]
    fn smbios3_ddr3_ddr3l_ddr4_ddr5_and_extended_64gib_dimms() {
        let mut table = Vec::new();

        // Type 0: BIOS / UEFI Info (formatted len 0x14 -> 16 body bytes)
        let mut t0 = [0u8; 0x10];
        t0[0x04 - 4] = 1; // vendor
        t0[0x05 - 4] = 2; // version
        t0[0x08 - 4] = 3; // release date
        t0[0x13 - 4] = 0x08; // UEFI supported, bare-metal
        push_smbios_struct(
            &mut table,
            smbios::TYPE_BIOS_INFO,
            0x0000,
            &t0,
            &["American Megatrends Inc.", "F12", "04/15/2025"],
        );

        // Type 1: System Info
        let mut t1 = [0u8; 0x17];
        t1[0x04 - 4] = 1;
        t1[0x05 - 4] = 2;
        push_smbios_struct(
            &mut table,
            smbios::TYPE_SYSTEM_INFO,
            0x0001,
            &t1,
            &["ASUSTeK COMPUTER INC.", "Astralis Workstation"],
        );

        // Type 2: Baseboard Info
        let mut t2 = [0u8; 0x0B];
        t2[0x04 - 4] = 1;
        t2[0x05 - 4] = 2;
        push_smbios_struct(
            &mut table,
            smbios::TYPE_BASEBOARD_INFO,
            0x0002,
            &t2,
            &["ASUSTeK COMPUTER INC.", "P8Z68-V PRO"],
        );

        // Type 16: Physical Memory Array (extended 256 GiB max capacity, 6 slots, Single-bit ECC)
        let mut t16 = [0u8; 0x13];
        t16[0x04 - 4] = 0x03; // System board
        t16[0x05 - 4] = 0x03; // System memory
        t16[0x06 - 4] = 0x05; // Single-bit ECC
        t16[0x07 - 4..0x0B - 4].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        t16[0x0D - 4..0x0F - 4].copy_from_slice(&6u16.to_le_bytes());
        let max_cap_256gib: u64 = 256 * 1024 * 1024 * 1024;
        t16[0x0F - 4..0x17 - 4].copy_from_slice(&max_cap_256gib.to_le_bytes());
        push_smbios_struct(&mut table, smbios::TYPE_MEMORY_ARRAY, 0x0010, &t16, &[]);

        // Type 17 #1: DDR3 8 GiB 1600 MT/s @ 1.50V
        let ddr3 = build_type17_body(
            8192, 1, 0, smbios::MEM_TYPE_DDR3, 1600, 2, 3, 0, 1600, 1500, 1500, 1500,
        );
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0011,
            &ddr3,
            &["DIMM_A1", "Samsung", "M378B1G73BH0-CK0   "],
        );

        // Type 17 #2: DDR3L 8 GiB 1600 MT/s @ 1.35V
        let ddr3l = build_type17_body(
            8192, 1, 0, smbios::MEM_TYPE_DDR3, 1600, 2, 3, 0, 1600, 1350, 1500, 1350,
        );
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0012,
            &ddr3l,
            &["DIMM_A2", "SK Hynix", "HMT41GU6AFR8A-PB"],
        );

        // Type 17 #3: DDR4 16 GiB (rated 2400, configured XMP 3200 MT/s!)
        let ddr4 = build_type17_body(
            16384, 1, 0, smbios::MEM_TYPE_DDR4, 2400, 2, 3, 0, 3200, 1200, 1200, 1200,
        );
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0013,
            &ddr4,
            &["DIMM_B1", "Crucial", "CT16G4DFRA32A"],
        );

        // Type 17 #4: DDR5 64 GiB (raw_size = 0x7FFF -> extended 32-bit size 65536 MiB!) @ 5600 MT/s
        let ddr5 = build_type17_body(
            0x7FFF, 1, 0, smbios::MEM_TYPE_DDR5, 4800, 2, 3, 65536, 5600, 1100, 1100, 1100,
        );
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0014,
            &ddr5,
            &["DIMM_B2", "G.Skill", "F5-5600J3636D32G"],
        );

        // Type 17 #5: LPDDR5 16 GiB @ 6400 MT/s
        let lpddr5 = build_type17_body(
            16384, 1, 0, smbios::MEM_TYPE_LPDDR5, 6400, 2, 3, 0, 6400, 1050, 1050, 1050,
        );
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0015,
            &lpddr5,
            &["ONBOARD_0", "Micron", "MT62F2G32D8DV"],
        );

        // Type 17 #6: Empty unpopulated DIMM slot
        let empty = build_type17_body(0, 1, 0, smbios::MEM_TYPE_DDR5, 0, 0, 0, 0, 0, 0, 0, 0);
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0016,
            &empty,
            &["DIMM_C1"],
        );

        // Type 127: End of Table
        push_smbios_struct(&mut table, smbios::TYPE_END_OF_TABLE, 0x00FF, &[], &[]);

        // Verify SMBIOS 3.x entry point verification + corrupt checksum rejection.
        let eps = build_smbios3_eps(3, 5, 0x0000_0001_2000_0000, table.len() as u32);
        let parsed_ep = parse_entry_point(&eps).expect("valid _SM3_ entry point should parse");
        assert!(parsed_ep.is_smbios3);
        assert_eq!((parsed_ep.major_version, parsed_ep.minor_version), (3, 5));
        assert_eq!(parsed_ep.table_phys_addr, 0x0000_0001_2000_0000);

        let mut bad_eps = eps;
        bad_eps[7] ^= 1;
        assert_eq!(parse_entry_point(&bad_eps), None);

        // Parse full table and verify all decoded metadata & DIMMs.
        let info = parse_table(&table, &parsed_ep);
        assert!(info.is_smbios3);
        assert_eq!(info.bios.as_ref().unwrap().vendor, "American Megatrends Inc.");
        assert!(info.bios.as_ref().unwrap().uefi_supported);
        assert_eq!(info.motherboard_summary(), "ASUSTeK COMPUTER INC. P8Z68-V PRO");
        assert_eq!(info.detect_hypervisor(), None);

        assert_eq!(info.memory_arrays.len(), 1);
        assert_eq!(info.memory_arrays[0].max_capacity_bytes, max_cap_256gib);
        assert_eq!(info.memory_arrays[0].ecc_description(), "Single-bit ECC");

        assert_eq!(info.dimms.len(), 5);
        assert_eq!(info.all_slots.len(), 6);
        assert_eq!(info.total_dimm_slots(), 6);
        assert_eq!(info.empty_dimm_slots(), 1);
        assert_eq!(
            info.total_installed_mib(),
            8192 + 8192 + 16384 + 65536 + 16384
        );

        assert_eq!(info.dimms[0].memory_type, "DDR3");
        assert_eq!(info.dimms[0].size_mib, 8192);
        assert_eq!(info.dimms[0].speed_mts, 1600);
        assert_eq!(info.dimms[0].slot_locator, "DIMM_A1");
        assert_eq!(info.dimms[0].part_number, "M378B1G73BH0-CK0"); // trimmed!

        assert_eq!(info.dimms[1].memory_type, "DDR3L");
        assert_eq!(info.dimms[1].manufacturer, "SK Hynix");

        assert_eq!(info.dimms[2].memory_type, "DDR4");
        assert_eq!(info.dimms[2].speed_mts, 3200); // configured preferred over rated 2400!

        assert_eq!(info.dimms[3].memory_type, "DDR5");
        assert_eq!(info.dimms[3].size_mib, 65536); // 64 GiB extended 32-bit size!
        assert_eq!(info.dimms[3].speed_mts, 5600);

        assert_eq!(info.dimms[4].memory_type, "LPDDR5");
        assert_eq!(info.dimms[4].speed_mts, 6400);
    }

    #[test]
    fn smbios2_vmware_and_qemu_hypervisor_detection() {
        // VMware SMBIOS 2.7 table.
        let mut vmware_tbl = Vec::new();
        let mut t1_vmw = [0u8; 0x17];
        t1_vmw[0x04 - 4] = 1;
        t1_vmw[0x05 - 4] = 2;
        push_smbios_struct(
            &mut vmware_tbl,
            smbios::TYPE_SYSTEM_INFO,
            1,
            &t1_vmw,
            &["VMware, Inc.", "VMware Virtual Platform"],
        );
        push_smbios_struct(&mut vmware_tbl, smbios::TYPE_END_OF_TABLE, 2, &[], &[]);

        let eps2 = build_smbios2_eps(2, 7, 0x000F_0000, vmware_tbl.len() as u16, 2);
        let parsed2 = parse_entry_point(&eps2).expect("valid _SM_ entry point should parse");
        assert!(!parsed2.is_smbios3);
        assert_eq!((parsed2.major_version, parsed2.minor_version), (2, 7));
        assert_eq!(parsed2.structure_count, Some(2));

        // Corrupt intermediate _DMI_ checksum must fail.
        let mut bad_dmi = eps2;
        bad_dmi[21] ^= 0xFF;
        assert_eq!(parse_entry_point(&bad_dmi), None);

        let vmw_info = parse_table(&vmware_tbl, &parsed2);
        assert_eq!(
            vmw_info.detect_hypervisor().as_deref(),
            Some("VMware Virtual Platform")
        );
        assert_eq!(
            vmw_info.motherboard_summary(),
            "VMware, Inc. VMware Virtual Platform"
        );

        // QEMU SMBIOS table.
        let mut qemu_tbl = Vec::new();
        push_smbios_struct(
            &mut qemu_tbl,
            smbios::TYPE_SYSTEM_INFO,
            1,
            &t1_vmw,
            &["QEMU", "Standard PC (Q35 + ICH9, 2009)"],
        );
        push_smbios_struct(&mut qemu_tbl, smbios::TYPE_END_OF_TABLE, 2, &[], &[]);
        let qemu_info = parse_table_raw(&qemu_tbl, None);
        assert_eq!(qemu_info.detect_hypervisor().as_deref(), Some("QEMU"));
    }

    #[test]
    fn frame_allocator_boot_info_reserves_kernel_and_initrd() {
        use astralis_abi::{BootFirmware, BootInfo};

        let ram = SimulatedRam::new_filled(8 * 1024 * 1024, 0xCC);
        // Place MemoryRegion array inside simulated RAM at physical offset 0x0010_0000.
        let regions = [MemoryRegion::new(0x0010_0000, 7 * 1024 * 1024, MemoryKind::Usable)];

        let mut boot = BootInfo::empty(BootFirmware::Uefi);
        boot.hhdm_offset = ram.base_addr();
        boot.memory_map_ptr = regions.as_ptr() as u64;
        boot.memory_map_len = regions.len();
        boot.kernel_phys_base = 0x0020_0000;
        boot.kernel_size = 512 * 1024;
        boot.initrd_phys = 0x0040_0000;
        boot.initrd_len = 256 * 1024;

        let mut alloc = FrameAllocator::new();
        unsafe {
            alloc
                .init_from_boot_info(&boot)
                .expect("init_from_boot_info should succeed");
        }

        // Neither kernel nor initrd physical pages may belong to any allocatable zone.
        assert_eq!(alloc.is_frame_allocated(0x0020_0000), None);
        assert_eq!(alloc.is_frame_allocated(0x0027_F000), None);
        assert_eq!(alloc.is_frame_allocated(0x0040_0000), None);
        assert_eq!(alloc.is_frame_allocated(0x0043_F000), None);

        // Drain a large batch of frames and assert none ever collide with kernel or initrd.
        for _ in 0..400 {
            let p = alloc.alloc_frame().unwrap();
            assert!(!(0x0020_0000..0x0028_0000).contains(&p));
            assert!(!(0x0040_0000..0x0044_0000).contains(&p));
        }
    }

    #[test]
    fn paging_split_2m_preserves_pat_huge_bit() {
        let ram = SimulatedRam::new_filled(4 * 1024 * 1024, 0x00);
        let regions = [MemoryRegion::new(0, 4 * 1024 * 1024, MemoryKind::Usable)];
        let mut frames = FrameAllocator::new();
        unsafe {
            frames
                .init_from_regions_mapped_with_min(&regions, ram.base_addr(), 0)
                .unwrap();
        }
        let pml4 = frames.alloc_frame_zeroed().unwrap();
        let mut mapper =
            unsafe { PageTableMapper::new_simulated(pml4, DEFAULT_HHDM_OFFSET, ram.base_addr()) };

        // Map a 2 MiB page using alternate PAT index 4 (`PAT_HUGE`, bit 12).
        let huge_flags = PageFlags::KERNEL_DATA | PageFlags::from_pat_index(PAT_INDEX_WC_ALT, true);
        let base_va = DEFAULT_HHDM_OFFSET + 0x0040_0000;
        mapper
            .map_2m(base_va, 0x0040_0000, huge_flags, &mut frames)
            .unwrap();
        let before = mapper.translate_virt_detailed(base_va + 0x2000).unwrap();
        assert_eq!(before.page_size, PageSize::Size2MiB);
        assert_eq!(before.pat_index, PAT_INDEX_WC_ALT);

        // Split the 2 MiB page by remapping a single 4 KiB page inside it as MMIO UC.
        mapper
            .map_4k_or_replace(base_va, 0x0040_0000, PageFlags::MMIO_UC, &mut frames)
            .unwrap();

        let target = mapper.translate_virt_detailed(base_va).unwrap();
        assert_eq!(target.page_size, PageSize::Size4KiB);
        assert_eq!(target.pat_index, PAT_INDEX_UC);

        // Sibling 4 KiB pages must preserve PAT index 4 translated from bit 12 -> bit 7 (`PAT_4K`).
        let sib = mapper.translate_virt_detailed(base_va + 0x2000).unwrap();
        assert_eq!(sib.page_size, PageSize::Size4KiB);
        assert_eq!(sib.pat_index, PAT_INDEX_WC_ALT);
        assert!(sib.flags.contains(PageFlags::PAT_4K));
    }

    #[test]
    fn smbios_parse_from_phys_lpddr4_and_extended_speed() {
        let ram = SimulatedRam::new_filled(64 * 1024, 0x00);

        // Build a Type 17 SMBIOS 3.3+ entry (length 0x5C -> 0x58 body bytes) with LPDDR4
        // and Extended Configured Speed (e.g., 72000 MT/s via 0xFFFF sentinel).
        let mut body = [0u8; 0x58];
        body[0x0C - 4..0x0E - 4].copy_from_slice(&16384u16.to_le_bytes()); // 16 GiB
        body[0x10 - 4] = 0; // empty Device Locator -> should fall back to Bank Locator!
        body[0x11 - 4] = 1; // Bank Locator
        body[0x12 - 4] = smbios::MEM_TYPE_LPDDR4;
        body[0x15 - 4..0x17 - 4].copy_from_slice(&0xFFFFu16.to_le_bytes()); // use extended speed
        body[0x17 - 4] = 2; // manufacturer
        body[0x1A - 4] = 3; // part number
        body[0x20 - 4..0x22 - 4].copy_from_slice(&0xFFFFu16.to_le_bytes()); // use extended cfg speed
        body[0x54 - 4..0x58 - 4].copy_from_slice(&68000u32.to_le_bytes());
        body[0x58 - 4..0x5C - 4].copy_from_slice(&72000u32.to_le_bytes());

        let mut table = Vec::new();
        push_smbios_struct(
            &mut table,
            smbios::TYPE_MEMORY_DEVICE,
            0x0020,
            &body,
            &["BANK_0", "Micron", "MT53E2G32D4NQ"],
        );
        push_smbios_struct(&mut table, smbios::TYPE_END_OF_TABLE, 0x00FF, &[], &[]);

        let table_phys = 0x2000u64;
        let eps_phys = 0x1000u64;
        let eps = build_smbios3_eps(3, 4, table_phys, table.len() as u32);

        unsafe {
            core::ptr::copy_nonoverlapping(
                eps.as_ptr(),
                (ram.base_addr() + eps_phys) as *mut u8,
                eps.len(),
            );
            core::ptr::copy_nonoverlapping(
                table.as_ptr(),
                (ram.base_addr() + table_phys) as *mut u8,
                table.len(),
            );
        }

        let info = unsafe { SmbiosInfo::parse_from_phys(eps_phys, ram.base_addr()) }
            .expect("parse_from_phys over simulated HHDM should succeed");
        assert_eq!(info.dimms.len(), 1);
        assert_eq!(info.dimms[0].memory_type, "LPDDR4");
        assert_eq!(info.dimms[0].slot_locator, "BANK_0");
        assert_eq!(info.dimms[0].size_mib, 16384);
        assert_eq!(info.dimms[0].speed_mts, 72000);
        assert_eq!(info.dimms[0].manufacturer, "Micron");
        assert_eq!(info.dimms[0].part_number, "MT53E2G32D4NQ");
    }
}

