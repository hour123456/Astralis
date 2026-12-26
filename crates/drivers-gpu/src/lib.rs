//! Native tiered GPU and display driver stack for Astralis OS:
//! - [`gop_vbe`]: Universal UEFI GOP / Legacy BIOS VBE linear framebuffer driver with PAT
//!   Write-Combining (`WC`) mapping hooks, dirty-rect clipping, and fast aligned 64-bit / SSE2 blitting.
//! - [`vmware_svga`]: Native VMware SVGA II (`0x15AD:0x0405`) 2D/FIFO hardware driver with
//!   dynamic modesetting, `SVGA_CMD_UPDATE` dirty-rect flush, and alpha hardware cursor support.
//! - [`bochs_bga`]: Native Bochs / QEMU BGA (`0x1234:0x1111`) VBE DISPI live modesetting driver
//!   supporting `800x600` through `1920x1080` @ 32bpp on QEMU `-vga std`.
//! - [`pcie_vendors`]: Native NVIDIA (GTX 600 / Kepler through RTX 50 / Blackwell), AMD Radeon
//!   (HD 7000 / GCN 1 through RX 9000 / RDNA 4), and Intel (HD 2000/3000 through Arc Battlemage)
//!   PCIe hardware discovery, telemetry decoders, and unified [`GpuManager`].

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod bochs_bga;
pub mod gop_vbe;
mod io;
pub mod pcie_vendors;
pub mod vmware_svga;

pub use astralis_abi::{
    DirtyRect, DisplayAdapter, DisplayMode, FramebufferInfo, GpuDeviceInfo, HalError, PixelFormat,
};
pub use bochs_bga::{
    calculate_bga_mode, is_bochs_bga_pci, is_valid_bga_id, BgaIoBackend, BgaModeParams,
    BochsBgaDisplay, HardwareBgaBackend, MockBgaBackend, BGA_STANDARD_MODES, BOCHS_BGA_DEVICE_ID,
    BOCHS_VENDOR_ID, VBE_DISPI_IOPORT_DATA, VBE_DISPI_IOPORT_INDEX,
};
pub use gop_vbe::{
    argb_to_rgb8888, argb_to_rgb8888_x2, blit_row_32bpp, blit_row_bgr8888_u64,
    blit_row_rgb8888_u64, clip_dirty_rect, convert_pixel_32, present_dirty_rect_to_framebuffer,
    GopVbeDisplay,
};
pub use pcie_vendors::{
    amd_model_name, classify_amd_arch, classify_intel_arch, classify_nvidia_arch, classify_pci_gpu,
    decode_amd_config_memsize, decode_intel_ggc_stolen_bytes, decode_nv_pmc_boot0,
    decode_nv_pmc_boot42, inspect_pci_gpu, intel_model_name, nvidia_model_name, AmdArch,
    GpuClassification, GpuManager, IntelGpuArch, NvidiaArch, NvidiaBoot0Info,
    AMD_MM_CONFIG_MEMSIZE_OFFSET, NV_PMC_BOOT_0_OFFSET, NV_PMC_BOOT_42_OFFSET, PCI_CLASS_DISPLAY,
    PCI_VENDOR_AMD, PCI_VENDOR_INTEL, PCI_VENDOR_NVIDIA,
};
pub use vmware_svga::{
    encode_cmd_define_alpha_cursor, encode_cmd_rect_copy, encode_cmd_update, negotiate_svga_id,
    HardwareSvgaBackend, MockSvgaBackend, SvgaIoBackend, VmwareSvgaDisplay,
    SVGA_CMD_DEFINE_ALPHA_CURSOR, SVGA_CMD_RECT_COPY, SVGA_CMD_UPDATE, SVGA_FIFO_MAX,
    SVGA_FIFO_MIN, SVGA_FIFO_NEXT_CMD, SVGA_FIFO_STOP, SVGA_ID_0, SVGA_ID_1, SVGA_ID_2,
    VMWARE_SVGA2_DEVICE_ID, VMWARE_VENDOR_ID,
};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use astralis_abi::{BootFirmware, BootInfo, MemoryKind, MemoryRegion, DEFAULT_HHDM_OFFSET};
    use drivers_platform::pci::{PciAccessMode, PciDevice};
    use kernel_mm::{
        FrameAllocator, PageFlags, PageSize, PageTableMapper, HUGE_PAGE_SIZE, PAT_INDEX_WC,
    };

    fn make_pci_gpu(vendor_id: u16, device_id: u16, bus: u8, dev: u8) -> PciDevice {
        PciDevice {
            segment: 0,
            bus,
            device: dev,
            function: 0,
            vendor_id,
            device_id,
            class_code: PCI_CLASS_DISPLAY,
            subclass: 0x00,
            prog_if: 0x00,
            revision: 0xA1,
            header_type: 0x00,
            subsystem_vendor_id: vendor_id,
            subsystem_id: device_id,
            irq_line: 11,
            irq_pin: 1,
            access: PciAccessMode::LegacyIo,
            hhdm_offset: DEFAULT_HHDM_OFFSET,
        }
    }

    // ========================================================================
    // 1. NVIDIA GTX 600+ / Kepler .. Blackwell + NV_PMC_BOOT_0 Telemetry Tests
    // ========================================================================

    #[test]
    fn nvidia_all_generations_and_boot0_decoder() {
        // Kepler (GTX 600 / 700: 0x0FC0..=0x11FF + GK208)
        assert_eq!(classify_nvidia_arch(0x0FC6), NvidiaArch::Kepler); // GTX 650
        assert_eq!(classify_nvidia_arch(0x1004), NvidiaArch::Kepler); // GTX 780
        assert_eq!(classify_nvidia_arch(0x1180), NvidiaArch::Kepler); // GTX 680
        assert_eq!(classify_nvidia_arch(0x11C0), NvidiaArch::Kepler); // GTX 660
        assert_eq!(classify_nvidia_arch(0x1287), NvidiaArch::Kepler); // GT 730 GK208
        assert!(NvidiaArch::Kepler.meets_baseline());
        assert!(nvidia_model_name(0x1180).contains("GTX 680"));

        // Maxwell (GTX 750 / 900)
        assert_eq!(classify_nvidia_arch(0x1380), NvidiaArch::Maxwell); // GTX 750 Ti
        assert_eq!(classify_nvidia_arch(0x13C2), NvidiaArch::Maxwell); // GTX 970
        assert_eq!(classify_nvidia_arch(0x1401), NvidiaArch::Maxwell); // GTX 960
        assert_eq!(classify_nvidia_arch(0x17C8), NvidiaArch::Maxwell); // GTX 980 Ti
        assert!(nvidia_model_name(0x1380).contains("GTX 750 Ti"));

        // Pascal (GTX 10)
        assert_eq!(classify_nvidia_arch(0x1B06), NvidiaArch::Pascal); // GTX 1080 Ti
        assert_eq!(classify_nvidia_arch(0x1B80), NvidiaArch::Pascal); // GTX 1080
        assert_eq!(classify_nvidia_arch(0x1C03), NvidiaArch::Pascal); // GTX 1060
        assert_eq!(classify_nvidia_arch(0x1C82), NvidiaArch::Pascal); // GTX 1050 Ti
        assert!(nvidia_model_name(0x1B06).contains("GTX 1080 Ti"));

        // Volta
        assert_eq!(classify_nvidia_arch(0x1D81), NvidiaArch::Volta);

        // Turing (GTX 16 / RTX 20)
        assert_eq!(classify_nvidia_arch(0x1E07), NvidiaArch::Turing); // RTX 2080 Ti
        assert_eq!(classify_nvidia_arch(0x1F08), NvidiaArch::Turing); // RTX 2060
        assert_eq!(classify_nvidia_arch(0x2182), NvidiaArch::Turing); // GTX 1660 Ti
        assert_eq!(classify_nvidia_arch(0x21C4), NvidiaArch::Turing); // GTX 1660 SUPER

        // Ampere (RTX 30)
        assert_eq!(classify_nvidia_arch(0x2204), NvidiaArch::Ampere); // RTX 3090
        assert_eq!(classify_nvidia_arch(0x2206), NvidiaArch::Ampere); // RTX 3080
        assert_eq!(classify_nvidia_arch(0x2484), NvidiaArch::Ampere); // RTX 3070
        assert_eq!(classify_nvidia_arch(0x2504), NvidiaArch::Ampere); // RTX 3060

        // Ada Lovelace (RTX 40)
        assert_eq!(classify_nvidia_arch(0x2684), NvidiaArch::AdaLovelace); // RTX 4090
        assert_eq!(classify_nvidia_arch(0x2704), NvidiaArch::AdaLovelace); // RTX 4080
        assert_eq!(classify_nvidia_arch(0x2786), NvidiaArch::AdaLovelace); // RTX 4070
        assert_eq!(classify_nvidia_arch(0x2882), NvidiaArch::AdaLovelace); // RTX 4060
        assert!(nvidia_model_name(0x2684).contains("RTX 4090"));

        // Blackwell (RTX 50)
        assert_eq!(classify_nvidia_arch(0x2B85), NvidiaArch::Blackwell); // RTX 5090
        assert_eq!(classify_nvidia_arch(0x2C02), NvidiaArch::Blackwell); // RTX 5080
        assert_eq!(classify_nvidia_arch(0x2C05), NvidiaArch::Blackwell); // RTX 5070 Ti
        assert_eq!(classify_nvidia_arch(0x2F04), NvidiaArch::Blackwell); // RTX 5070
        assert!(nvidia_model_name(0x2B85).contains("RTX 5090"));

        // Legacy pre-Kepler
        assert_eq!(classify_nvidia_arch(0x0DC0), NvidiaArch::Legacy);
        assert!(!NvidiaArch::Legacy.meets_baseline());

        // BAR0 NV_PMC_BOOT_0 silicon ID decoder
        let gk104 = decode_nv_pmc_boot0(0x0E40_00A2).expect("GK104 boot0");
        assert_eq!(gk104.chipset, 0x0E4);
        assert_eq!(gk104.architecture, NvidiaArch::Kepler);
        assert_eq!(gk104.chip_code, "GK104");
        assert_eq!((gk104.rev_major, gk104.rev_minor), (0xA, 2));

        let ad102 = decode_nv_pmc_boot0(0x1920_00A1).expect("AD102 boot0");
        assert_eq!(ad102.architecture, NvidiaArch::AdaLovelace);
        assert_eq!(ad102.chip_code, "AD102");

        let gb202 = decode_nv_pmc_boot0(0x1B20_00A1).expect("GB202 boot0");
        assert_eq!(gb202.architecture, NvidiaArch::Blackwell);
        assert_eq!(gb202.chip_code, "GB202");

        assert_eq!(decode_nv_pmc_boot0(0x0000_0000), None);
        assert_eq!(decode_nv_pmc_boot0(0xFFFF_FFFF), None);
    }

    // ========================================================================
    // 2. AMD HD 7000+ / GCN 1-5 / RDNA 1-4 + MM_CONFIG_MEMSIZE Tests
    // ========================================================================

    #[test]
    fn amd_radeon_all_generations_and_memsize_decoder() {
        // HD 7000 / GCN 1 (Tahiti, Pitcairn, Cape Verde)
        assert_eq!(classify_amd_arch(0x6798), AmdArch::Gcn1); // HD 7970
        assert_eq!(classify_amd_arch(0x679A), AmdArch::Gcn1); // HD 7950
        assert_eq!(classify_amd_arch(0x6818), AmdArch::Gcn1); // HD 7870
        assert_eq!(classify_amd_arch(0x6819), AmdArch::Gcn1); // HD 7850
        assert_eq!(classify_amd_arch(0x683D), AmdArch::Gcn1); // HD 7770
        assert_eq!(classify_amd_arch(0x683F), AmdArch::Gcn1); // HD 7750
        assert!(AmdArch::Gcn1.meets_baseline());
        assert!(amd_model_name(0x6798).contains("HD 7970"));

        // GCN 2 (Hawaii / Bonaire)
        assert_eq!(classify_amd_arch(0x67B0), AmdArch::Gcn2); // R9 290X
        assert_eq!(classify_amd_arch(0x6658), AmdArch::Gcn2); // R7 260X

        // GCN 3 (Tonga / Fiji)
        assert_eq!(classify_amd_arch(0x6939), AmdArch::Gcn3); // R9 380
        assert_eq!(classify_amd_arch(0x7300), AmdArch::Gcn3); // R9 Fury

        // GCN 4 (Polaris RX 400/500)
        assert_eq!(classify_amd_arch(0x67DF), AmdArch::Gcn4); // RX 480/580
        assert_eq!(classify_amd_arch(0x67EF), AmdArch::Gcn4); // RX 460
        assert_eq!(classify_amd_arch(0x67FF), AmdArch::Gcn4); // RX 560

        // GCN 5 (Vega)
        assert_eq!(classify_amd_arch(0x687F), AmdArch::Gcn5); // RX Vega 56/64
        assert_eq!(classify_amd_arch(0x66AF), AmdArch::Gcn5); // Radeon VII

        // RDNA 1..4 (RX 5000 / 6000 / 7000 / 9000)
        assert_eq!(classify_amd_arch(0x731F), AmdArch::Rdna1); // RX 5700 XT
        assert_eq!(classify_amd_arch(0x7340), AmdArch::Rdna1); // RX 5500 XT
        assert_eq!(classify_amd_arch(0x73BF), AmdArch::Rdna2); // RX 6800/6900 XT
        assert_eq!(classify_amd_arch(0x73DF), AmdArch::Rdna2); // RX 6700 XT
        assert_eq!(classify_amd_arch(0x73FF), AmdArch::Rdna2); // RX 6600 XT
        assert_eq!(classify_amd_arch(0x744C), AmdArch::Rdna3); // RX 7900 XTX
        assert_eq!(classify_amd_arch(0x747E), AmdArch::Rdna3); // RX 7800 XT
        assert_eq!(classify_amd_arch(0x7480), AmdArch::Rdna3); // RX 7600
        assert_eq!(classify_amd_arch(0x7550), AmdArch::Rdna4); // RX 9070 XT
        assert_eq!(classify_amd_arch(0x7590), AmdArch::Rdna4); // RX 9060 XT
        assert!(amd_model_name(0x744C).contains("RX 7900"));

        // Legacy TeraScale
        assert_eq!(classify_amd_arch(0x6738), AmdArch::Legacy);
        assert!(!AmdArch::Legacy.meets_baseline());

        // MM_CONFIG_MEMSIZE (MiB -> bytes)
        assert_eq!(decode_amd_config_memsize(8192), Some(8u64 * 1024 * 1024 * 1024));
        assert_eq!(decode_amd_config_memsize(24576), Some(24u64 * 1024 * 1024 * 1024));
        assert_eq!(decode_amd_config_memsize(0), None);
        assert_eq!(decode_amd_config_memsize(0xFFFF_FFFF), None);
        assert_eq!(decode_amd_config_memsize(300_000), None);
    }

    // ========================================================================
    // 3. Intel, VMware, Bochs, VirtualBox, VirtIO Classification Tests
    // ========================================================================

    #[test]
    fn intel_vmware_bochs_classification_and_ggc() {
        // Intel HD 2000/3000 (Sandy Bridge) -> Arc Battlemage
        assert_eq!(classify_intel_arch(0x0102), IntelGpuArch::SandyBridge);
        assert_eq!(classify_intel_arch(0x0126), IntelGpuArch::SandyBridge);
        assert!(IntelGpuArch::SandyBridge.meets_baseline());
        assert!(intel_model_name(0x0126).contains("HD Graphics 3000"));

        assert_eq!(classify_intel_arch(0x0162), IntelGpuArch::IvyBridge); // HD 4000
        assert_eq!(classify_intel_arch(0x0412), IntelGpuArch::Haswell); // HD 4600
        assert_eq!(classify_intel_arch(0x1616), IntelGpuArch::Broadwell); // HD 5500
        assert_eq!(classify_intel_arch(0x1912), IntelGpuArch::Skylake); // HD 530
        assert_eq!(classify_intel_arch(0x5912), IntelGpuArch::KabyCoffeeLake); // HD 630
        assert_eq!(classify_intel_arch(0x3E92), IntelGpuArch::KabyCoffeeLake); // UHD 630
        assert_eq!(classify_intel_arch(0x8A52), IntelGpuArch::IceLake);
        assert_eq!(classify_intel_arch(0x9A49), IntelGpuArch::IrisXe); // Tiger Lake Xe
        assert_eq!(classify_intel_arch(0x4680), IntelGpuArch::IrisXe); // UHD 770
        assert_eq!(classify_intel_arch(0x56A0), IntelGpuArch::ArcAlchemist); // Arc A770
        assert_eq!(classify_intel_arch(0xE20B), IntelGpuArch::ArcBattlemage); // Arc B580
        assert_eq!(classify_intel_arch(0x64A0), IntelGpuArch::ArcBattlemage); // Arc 140V
        assert_eq!(classify_intel_arch(0x0046), IntelGpuArch::Legacy);
        assert!(!IntelGpuArch::Legacy.meets_baseline());

        // GGC stolen memory decoding
        assert_eq!(decode_intel_ggc_stolen_bytes(0x0010, false), 64 * 1024 * 1024); // GMS=2 -> 64 MiB
        assert_eq!(decode_intel_ggc_stolen_bytes(0x0200, true), 64 * 1024 * 1024); // Gen9+ GMS=2 -> 64 MiB

        // VMware SVGA II & Bochs BGA
        let svga_cls = classify_pci_gpu(VMWARE_VENDOR_ID, VMWARE_SVGA2_DEVICE_ID);
        assert_eq!(svga_cls.driver_hint, "vmware-svga2");
        assert!(svga_cls.model_name.contains("SVGA II"));

        let bga_cls = classify_pci_gpu(BOCHS_VENDOR_ID, BOCHS_BGA_DEVICE_ID);
        assert_eq!(bga_cls.driver_hint, "bochs-bga");
        assert!(bga_cls.model_name.contains("BGA"));
    }

    // ========================================================================
    // 4. Pixel Format Conversion, Fast Blitters, Dirty-Rect Clipping & PAT WC
    // ========================================================================

    #[test]
    fn pixel_conversion_and_fast_row_blitters_all_alignments() {
        // 0xAA_RR_GG_BB -> Rgb8888 0xAA_BB_GG_RR
        assert_eq!(argb_to_rgb8888(0xFF11_2233), 0xFF33_2211);
        assert_eq!(argb_to_rgb8888(0x80AB_CDEF), 0x80EF_CDAB);
        assert_eq!(convert_pixel_32(0xFF11_2233, PixelFormat::Bgr8888), 0xFF11_2233);
        assert_eq!(convert_pixel_32(0xFF11_2233, PixelFormat::Rgb8888), 0xFF33_2211);

        // 64-bit SWAR pair conversion
        let pair = ((0x80AA_BBCCu64) << 32) | (0xFF11_2233u64);
        let expected_pair = ((0x80CC_BBAAu64) << 32) | (0xFF33_2211u64);
        assert_eq!(argb_to_rgb8888_x2(pair), expected_pair);

        // Exercise both u64 SWAR and blit_row_32bpp (SSE2 on x86_64 host) across odd offsets & lengths.
        for start_off in 0..5usize {
            for len in [0usize, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 33, 65] {
                let src: Vec<u32> = (0..(len + 8))
                    .map(|i| 0xFF00_0000 | (((i as u32) * 3) << 16) | (((i as u32) * 5) << 8) | ((i as u32) * 7))
                    .collect();

                // Test Bgr8888 (u64 path + active path)
                let mut dst_u64 = vec![0xDEAD_BEEFu32; start_off + len + 4];
                let mut dst_fast = vec![0xDEAD_BEEFu32; start_off + len + 4];
                unsafe {
                    blit_row_bgr8888_u64(dst_u64.as_mut_ptr().add(start_off), src.as_ptr().add(1), len);
                    blit_row_32bpp(
                        dst_fast.as_mut_ptr().add(start_off),
                        src.as_ptr().add(1),
                        len,
                        PixelFormat::Bgr8888,
                    );
                }
                assert_eq!(&dst_u64[..start_off], &vec![0xDEAD_BEEF; start_off][..]);
                assert_eq!(&dst_u64[start_off..start_off + len], &src[1..1 + len]);
                assert_eq!(&dst_u64[start_off + len..], &[0xDEAD_BEEF; 4]);
                assert_eq!(dst_fast, dst_u64);

                // Test Rgb8888 (u64 SWAR path + active path)
                let mut rgb_u64 = vec![0xCAFE_BABEu32; start_off + len + 4];
                let mut rgb_fast = vec![0xCAFE_BABEu32; start_off + len + 4];
                unsafe {
                    blit_row_rgb8888_u64(rgb_u64.as_mut_ptr().add(start_off), src.as_ptr().add(1), len);
                    blit_row_32bpp(
                        rgb_fast.as_mut_ptr().add(start_off),
                        src.as_ptr().add(1),
                        len,
                        PixelFormat::Rgb8888,
                    );
                }
                let expected_rgb: Vec<u32> = src[1..1 + len].iter().copied().map(argb_to_rgb8888).collect();
                assert_eq!(&rgb_u64[..start_off], &vec![0xCAFE_BABE; start_off][..]);
                assert_eq!(&rgb_u64[start_off..start_off + len], &expected_rgb[..]);
                assert_eq!(&rgb_u64[start_off + len..], &[0xCAFE_BABE; 4]);
                assert_eq!(rgb_fast, rgb_u64);
            }
        }
    }

    #[test]
    fn gop_vbe_dirty_rect_clipping_bgr_rgb_and_pat_wc_hook() {
        // Pure clip_dirty_rect boundary cases
        assert_eq!(clip_dirty_rect(DirtyRect::new(0, 0, 0, 10), 100, 100), None);
        assert_eq!(clip_dirty_rect(DirtyRect::new(100, 0, 10, 10), 100, 100), None);
        assert_eq!(clip_dirty_rect(DirtyRect::new(0, 100, 10, 10), 100, 100), None);
        assert_eq!(
            clip_dirty_rect(DirtyRect::new(90, 85, 50, 40), 100, 100),
            Some(DirtyRect::new(90, 85, 10, 15))
        );

        // GopVbeDisplay dirty-rect partial copy with stride > width and Rgb8888 conversion
        let width = 32u32;
        let height = 24u32;
        let dst_stride = 40u32;
        let mut vram = vec![0x1111_1111u32; (dst_stride * height) as usize];
        let fb_info = FramebufferInfo {
            phys_addr: 0xE000_0000,
            virt_addr: vram.as_mut_ptr() as u64,
            size: vram.len() * 4,
            width,
            height,
            stride: dst_stride,
            bpp: 32,
            format: PixelFormat::Rgb8888,
        };

        let mut gop = unsafe { GopVbeDisplay::from_mapped(fb_info, BootFirmware::Uefi, false).unwrap() };
        assert_eq!(gop.info().driver_name, "astralis-gop");
        assert_eq!(gop.current_mode(), DisplayMode::new(32, 24, 32, 60));
        assert!(gop.set_mode(32, 24).is_ok());
        assert_eq!(gop.set_mode(640, 480), Err(HalError::NotSupported));

        // Fill backbuffer with 0xFF_RR_GG_BB = 0xFF10_2030 -> Rgb8888 should write 0xFF30_2010
        let backbuffer = vec![0xFF10_2030u32; (width * height) as usize];

        // Present partial rectangle overlapping the right/bottom edge: (28, 20, 12, 10) -> clips to (28, 20, 4, 4)
        gop.present_rect(DirtyRect::new(28, 20, 12, 10), &backbuffer, width as usize)
            .expect("clipped dirty rect should succeed");

        for y in 0..height {
            for x in 0..dst_stride {
                let got = vram[(y * dst_stride + x) as usize];
                if x >= 28 && x < 32 && y >= 20 && y < 24 {
                    assert_eq!(got, 0xFF30_2010, "wrong converted pixel at ({x},{y})");
                } else {
                    assert_eq!(got, 0x1111_1111, "pixel outside dirty rect clobbered at ({x},{y})");
                }
            }
        }

        // Completely out-of-bounds rect is a clean no-op
        gop.present_rect(DirtyRect::new(200, 200, 10, 10), &backbuffer, width as usize)
            .unwrap();

        // Too-small backbuffer returns BufferTooSmall
        assert_eq!(
            gop.present_full(&backbuffer[..16], width as usize),
            Err(HalError::BufferTooSmall)
        );

        // Full flush updates entire visible region while leaving padding stride columns untouched
        gop.present_full(&backbuffer, width as usize).unwrap();
        assert_eq!(vram[0], 0xFF30_2010);
        assert_eq!(vram[31], 0xFF30_2010);
        assert_eq!(vram[32], 0x1111_1111); // padding beyond width

        // Verify PAT Write-Combining remapping hook against a real simulated 4-level PageTableMapper
        let align = HUGE_PAGE_SIZE;
        let sim_size = 4 * 1024 * 1024;
        let mut backing = vec![0u8; sim_size + align];
        let aligned_base = ((backing.as_mut_ptr() as usize) + align - 1) & !(align - 1);
        let regions = [MemoryRegion::new(0, sim_size as u64, MemoryKind::Usable)];
        let mut frames = FrameAllocator::new();
        unsafe {
            frames
                .init_from_regions_mapped_with_min(&regions, aligned_base as u64, 0)
                .unwrap();
        }
        let pml4 = frames.alloc_frame_zeroed().unwrap();
        let mut mapper = unsafe {
            PageTableMapper::new_simulated(pml4, DEFAULT_HHDM_OFFSET, aligned_base as u64)
        };
        let wc_virt = gop.enable_pat_wc_with_mapper(&mut mapper, &mut frames).unwrap();
        assert_eq!(wc_virt, DEFAULT_HHDM_OFFSET + 0xE000_0000);
        assert!(gop.pat_wc_enabled());
        assert!(gop.info().pat_wc_enabled);
        let tr = mapper.translate_virt_detailed(wc_virt).unwrap();
        assert_eq!(tr.phys_addr, 0xE000_0000);
        assert_eq!(tr.pat_index, PAT_INDEX_WC);
        assert_eq!(tr.page_size, PageSize::Size4KiB);
        assert!(tr.flags.contains(PageFlags::WRITE_THROUGH));
        assert!(!tr.flags.contains(PageFlags::NO_CACHE));
    }

    // ========================================================================
    // 5. VMware SVGA II Register Handshake, FIFO Ring, Dirty Rect & Cursor Tests
    // ========================================================================

    #[test]
    fn vmware_svga_init_modeset_fifo_update_cursor_and_wraparound() {
        // 16 MiB mock VRAM, 64 KiB FIFO
        let mock = MockSvgaBackend::new(2560, 1600, 16 * 1024 * 1024, 65536);
        let mut svga = VmwareSvgaDisplay::init_with_backend(
            mock,
            0x1070,
            0xE800_0000,
            0xFE00_0000,
            true,
            1280,
            800,
        )
        .expect("SVGA II mock init should succeed");

        assert_eq!(svga.svga_id(), SVGA_ID_2);
        assert_eq!(svga.current_mode(), DisplayMode::new(1280, 800, 32, 60));
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CONFIG_DONE as usize], 1);
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_ENABLE as usize], 1);

        let info = svga.info();
        assert_eq!(info.vendor_id, VMWARE_VENDOR_ID);
        assert_eq!(info.device_id, VMWARE_SVGA2_DEVICE_ID);
        assert_eq!(info.driver_name, "vmware-svga2");
        assert!(info.pat_wc_enabled);
        assert!(info.hw_cursor_supported);
        assert!(info.dirty_rect_supported);

        // Present dirty rect -> copies pixels to BAR1 FB AND emits SVGA_CMD_UPDATE in FIFO
        let mut src = vec![0u32; 1280 * 800];
        for y in 10..20 {
            for x in 15..35 {
                src[y * 1280 + x] = 0xFF44_88CC;
            }
        }
        svga.present_rect(DirtyRect::new(15, 10, 20, 10), &src, 1280)
            .unwrap();
        assert_eq!(svga.backend().fb[10 * 1280 + 15], 0xFF44_88CC);
        assert_eq!(svga.backend().fb[9 * 1280 + 15], 0);

        let cmds = svga.backend_mut().drain_fifo();
        assert_eq!(cmds, encode_cmd_update(15, 10, 20, 10).to_vec());

        // Define 4x4 ARGB alpha cursor + position/visibility registers
        let cursor_pixels = [0xFFFF_FFFFu32; 16];
        svga.define_alpha_cursor(1, 0, 0, 4, 4, &cursor_pixels).unwrap();
        let cursor_cmds = svga.backend_mut().drain_fifo();
        let expected_cursor =
            encode_cmd_define_alpha_cursor(1, 0, 0, 4, 4, &cursor_pixels).unwrap();
        assert_eq!(cursor_cmds, expected_cursor);

        svga.set_cursor_pos(640, 400, true).unwrap();
        assert_eq!(svga.cursor_state(), (640, 400, true));
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CURSOR_ID as usize], 1);
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CURSOR_X as usize], 640);
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CURSOR_Y as usize], 400);
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CURSOR_ON as usize], 1);

        svga.set_cursor_pos(-10, 50, false).unwrap();
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CURSOR_X as usize], 0);
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CURSOR_ON as usize], 0);

        // Dynamic live mode switch to 1920x1080
        let mode1080 = svga.set_mode(1920, 1080).unwrap();
        assert_eq!(mode1080, DisplayMode::new(1920, 1080, 32, 60));
        assert_eq!(svga.framebuffer_info().stride, 1920);
        assert_eq!(svga.set_mode(3840, 2160), Err(HalError::NotSupported));

        // FIFO ring wrap-around verification using a small 256-byte FIFO
        let mut small_mock = MockSvgaBackend::new(1024, 768, 4 * 1024 * 1024, 256);
        small_mock.regs[vmware_svga::SVGA_REG_CAPABILITIES as usize] =
            vmware_svga::SVGA_CAP_RECT_COPY;
        let mut wrap_svga = VmwareSvgaDisplay::init_with_backend(
            small_mock,
            0x1070,
            0xE000_0000,
            0xFE00_0000,
            false,
            800,
            600,
        )
        .unwrap();
        assert_eq!(wrap_svga.fifo_bounds(), (16, 256));

        // Verify SVGA_CMD_RECT_COPY submission
        wrap_svga.cmd_rect_copy(0, 0, 100, 100, 64, 32).unwrap();
        assert_eq!(
            wrap_svga.backend_mut().drain_fifo(),
            encode_cmd_rect_copy(0, 0, 100, 100, 64, 32).to_vec()
        );

        // Push 20 update packets (20 * 20 = 400 bytes > 240-byte ring), draining periodically to force wrap-around
        for i in 0..20u32 {
            let rect = DirtyRect::new(i * 4, i * 2, 16, 16);
            wrap_svga.cmd_update(rect).unwrap();
            let got = wrap_svga.backend_mut().drain_fifo();
            assert_eq!(got, encode_cmd_update(i * 4, i * 2, 16, 16).to_vec());
        }
    }

    // ========================================================================
    // 6. Bochs / QEMU BGA Live Resolution Switching & Mode Calculation Tests
    // ========================================================================

    #[test]
    fn bochs_bga_mode_calculation_and_live_resolution_switching() {
        let vram_16m = 16u64 * 1024 * 1024;
        for &(w, h) in BGA_STANDARD_MODES {
            let p = calculate_bga_mode(w, h, 32, vram_16m, 2560, 1600)
                .expect("standard BGA mode must fit in 16 MiB");
            assert_eq!(p.width as u32, w);
            assert_eq!(p.height as u32, h);
            assert_eq!(p.bpp, 32);
            assert_eq!(p.pitch_bytes, (w as usize) * 4);
            assert_eq!(p.frame_bytes, (w as usize) * (h as usize) * 4);
        }

        // Reject invalid alignment, tiny size, unsupported bpp, VRAM overflow
        assert_eq!(
            calculate_bga_mode(1025, 768, 32, vram_16m, 2560, 1600),
            Err(HalError::InvalidParam)
        );
        assert_eq!(
            calculate_bga_mode(160, 120, 32, vram_16m, 2560, 1600),
            Err(HalError::InvalidParam)
        );
        assert_eq!(
            calculate_bga_mode(1024, 768, 16, vram_16m, 2560, 1600),
            Err(HalError::NotSupported)
        );
        assert_eq!(
            calculate_bga_mode(1920, 1080, 32, 4 * 1024 * 1024, 2560, 1600),
            Err(HalError::BufferTooSmall)
        );

        // Live resolution switching through MockBgaBackend
        let mock = MockBgaBackend::new(16 * 1024 * 1024, 2560, 1600);
        let mut bga = BochsBgaDisplay::init_with_backend(
            mock,
            BOCHS_VENDOR_ID,
            BOCHS_BGA_DEVICE_ID,
            0xFD00_0000,
            true,
            1024,
            768,
        )
        .expect("BGA init should succeed");

        assert_eq!(bga.bga_id(), bochs_bga::VBE_DISPI_ID5);
        assert_eq!(bga.current_mode(), DisplayMode::new(1024, 768, 32, 60));
        assert_eq!(bga.supported_modes().len(), BGA_STANDARD_MODES.len());
        assert_eq!(bga.info().driver_name, "bochs-bga");

        for &(w, h) in BGA_STANDARD_MODES {
            let mode = bga.set_mode(w, h).expect("live BGA mode switch should succeed");
            assert_eq!(mode, DisplayMode::new(w, h, 32, 60));
            assert_eq!(bga.framebuffer_info().width, w);
            assert_eq!(bga.framebuffer_info().height, h);
            assert_eq!(bga.framebuffer_info().stride, w);
            assert_eq!(
                bga.backend().regs[bochs_bga::VBE_DISPI_INDEX_ENABLE as usize],
                bochs_bga::VBE_DISPI_ENABLED | bochs_bga::VBE_DISPI_LFB_ENABLED
            );
        }

        // Blit a dirty rect at 1920x1080 after switching
        let mut frame = vec![0u32; 1920 * 1080];
        frame[5 * 1920 + 10] = 0xFFAA_BBCC;
        bga.present_rect(DirtyRect::new(10, 5, 8, 4), &frame, 1920).unwrap();
        assert_eq!(bga.backend().fb[5 * 1920 + 10], 0xFFAA_BBCC);
    }

    // ========================================================================
    // 7. GpuManager::probe_all Multi-GPU Inventory & Tiered Selection Tests
    // ========================================================================

    #[test]
    fn gpu_manager_probe_all_populates_all_gpus_and_activates_gop_fallback() {
        let mut vram = vec![0u32; 64 * 48];
        let mut boot_info = BootInfo::empty(BootFirmware::Uefi);
        boot_info.framebuffer = FramebufferInfo {
            phys_addr: 0xD000_0000,
            virt_addr: vram.as_mut_ptr() as u64,
            size: vram.len() * 4,
            width: 64,
            height: 48,
            stride: 64,
            bpp: 32,
            format: PixelFormat::Bgr8888,
        };

        // Simulated PCIe bus with NVIDIA RTX 4090 + Intel UHD 770 + AMD RX 7900 XTX + non-GPU NIC
        let mut nic = make_pci_gpu(0x8086, 0x100E, 0, 3);
        nic.class_code = 0x02; // Ethernet NIC — must NOT appear in GPU list

        let pci_devices = vec![
            make_pci_gpu(PCI_VENDOR_INTEL, 0x4680, 0, 2),  // Intel UHD 770 (Iris Xe)
            make_pci_gpu(PCI_VENDOR_NVIDIA, 0x2684, 1, 0), // NVIDIA RTX 4090 (Ada Lovelace)
            make_pci_gpu(PCI_VENDOR_AMD, 0x744C, 2, 0),    // AMD RX 7900 XTX (RDNA 3)
            nic,
        ];

        let mut mgr = GpuManager::probe_all(&boot_info, &pci_devices, DEFAULT_HHDM_OFFSET);
        assert!(mgr.has_display());
        assert_eq!(mgr.devices().len(), 3);
        // Primary discrete GPU (NVIDIA RTX 4090 at index 1) should be selected for active GOP binding
        assert_eq!(mgr.active_index(), Some(1));

        let active = mgr.active_info().unwrap();
        assert_eq!(active.vendor_id, PCI_VENDOR_NVIDIA);
        assert_eq!(active.device_id, 0x2684);
        assert!(active.model_name.contains("RTX 4090"));
        assert!(active.driver_name.contains("astralis-gop"));
        assert_eq!(active.current_mode, DisplayMode::new(64, 48, 32, 60));

        // Present pixels through GpuManager into the active display adapter
        let backbuffer = vec![0xFF12_3456u32; 64 * 48];
        mgr.present_rect(DirtyRect::new(4, 4, 8, 8), &backbuffer, 64)
            .unwrap();
        assert_eq!(vram[4 * 64 + 4], 0xFF12_3456);
        assert_eq!(vram[0], 0);
    }

    #[test]
    fn svga_config_done_survives_live_modeset_and_vbe_24bpp_and_boot42() {
        // 1. Verify SVGA_REG_CONFIG_DONE stays asserted after live set_mode (QEMU resets it on ENABLE=0)
        let mut mock = MockSvgaBackend::new(2560, 1600, 16 * 1024 * 1024, 65536);
        mock.auto_drain_on_sync = true;
        let mut svga = VmwareSvgaDisplay::init_with_backend(
            mock,
            0x1070,
            0xE800_0000,
            0xFE00_0000,
            true,
            1024,
            768,
        )
        .unwrap();
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CONFIG_DONE as usize], 1);
        svga.set_mode(1920, 1080).unwrap();
        assert_eq!(svga.backend().regs[vmware_svga::SVGA_REG_CONFIG_DONE as usize], 1);

        // Verify GpuManager::from_adapter synchronizes active_info().current_mode on set_mode
        let mut mgr = GpuManager::from_adapter(alloc::boxed::Box::new(svga), Vec::new());
        assert_eq!(mgr.current_mode(), Some(DisplayMode::new(1920, 1080, 32, 60)));
        mgr.set_mode(1280, 720).unwrap();
        assert_eq!(mgr.active_info().unwrap().current_mode, DisplayMode::new(1280, 720, 32, 60));

        // 2. Verify Legacy BIOS VBE 24bpp BGR/RGB blitting
        let mut vram24 = vec![0u8; 16 * 8 * 3];
        let fb24 = FramebufferInfo {
            phys_addr: 0xFD00_0000,
            virt_addr: vram24.as_mut_ptr() as u64,
            size: vram24.len(),
            width: 16,
            height: 8,
            stride: 16,
            bpp: 24,
            format: PixelFormat::Bgr8888,
        };
        let mut vbe = unsafe { GopVbeDisplay::from_mapped(fb24, BootFirmware::LegacyBios, false).unwrap() };
        assert_eq!(vbe.info().driver_name, "astralis-vbe");
        let src24 = vec![0xFF11_2233u32; 16 * 8];
        vbe.present_rect(DirtyRect::new(2, 1, 3, 2), &src24, 16).unwrap();
        let off = (1 * 16 + 2) * 3;
        assert_eq!(&vram24[off..off + 3], &[0x33, 0x22, 0x11]); // B, G, R
        assert_eq!(&vram24[0..3], &[0, 0, 0]);

        // 3. Verify NV_PMC_BOOT_42 extended decoder (Ampere GA102 / Ada AD102 / Blackwell GB202)
        let ga102 = decode_nv_pmc_boot42((0x172u32 << 20) | (0xAu32 << 16) | (1u32 << 12)).unwrap();
        assert_eq!(ga102.architecture, NvidiaArch::Ampere);
        assert_eq!(ga102.chip_code, "GA102");
        assert_eq!((ga102.rev_major, ga102.rev_minor), (0xA, 1));
        assert_eq!(decode_nv_pmc_boot42(0), None);
        assert_eq!(decode_nv_pmc_boot42(0xFFFF_FFFF), None);
    }
}
