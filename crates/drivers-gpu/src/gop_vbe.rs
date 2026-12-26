//! Universal UEFI GOP & Legacy BIOS VBE linear framebuffer driver implementing
//! [`astralis_abi::DisplayAdapter`].
//!
//! Features:
//! - Full support for 32bpp `Bgr8888` (`0x00RRGGBB`) and `Rgb8888` (`0x00BBGGRR`) plus
//!   24bpp fallback for legacy VBE modes.
//! - PAT Write-Combining (WC) VRAM mapping hooks integrated with `kernel_mm::PageTableMapper`.
//! - Exact dirty-rect clipping, bounds validation, partial copy (`present_rect`), and
//!   full-screen flush (`present_full`).
//! - Fast aligned 64-bit SWAR and SSE2 128-bit row blitters followed by `sfence` to drain
//!   WC store buffers cleanly.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use astralis_abi::{
    BootFirmware, BootInfo, DirtyRect, DisplayAdapter, DisplayMode, FramebufferInfo, GpuDeviceInfo,
    HalError, PixelFormat,
};
use kernel_mm::{FrameSource, MapError, PageTableMapper};

use crate::io;

/// Converts a single `0xAARRGGBB` pixel (little-endian `[B, G, R, A]`) into
/// `PixelFormat::Rgb8888` (`0xAABBGGRR`, little-endian `[R, G, B, A]`).
#[inline(always)]
pub const fn argb_to_rgb8888(px: u32) -> u32 {
    let r = (px >> 16) & 0xFF;
    let b = px & 0xFF;
    (px & 0xFF00_FF00) | (b << 16) | r
}

/// Converts a packed pair of two `0xAARRGGBB` pixels in a `u64` into `PixelFormat::Rgb8888`
/// using branchless 64-bit SWAR bit operations.
#[inline(always)]
pub const fn argb_to_rgb8888_x2(pair: u64) -> u64 {
    let keep_ag = pair & 0xFF00_FF00_FF00_FF00;
    let r_to_b = (pair >> 16) & 0x0000_00FF_0000_00FF;
    let b_to_r = (pair & 0x0000_00FF_0000_00FF) << 16;
    keep_ag | r_to_b | b_to_r
}

/// Converts a single `0xAARRGGBB` pixel into the native 32-bit word expected by `format`.
#[inline(always)]
pub const fn convert_pixel_32(px: u32, format: PixelFormat) -> u32 {
    match format {
        PixelFormat::Bgr8888 => px,
        PixelFormat::Rgb8888 => argb_to_rgb8888(px),
    }
}

/// Clips `rect` against a display surface of dimensions `(surface_width, surface_height)`.
///
/// Returns `None` if `rect` is empty or lies entirely outside the surface bounds.
#[inline]
pub const fn clip_dirty_rect(
    rect: DirtyRect,
    surface_width: u32,
    surface_height: u32,
) -> Option<DirtyRect> {
    if rect.is_empty() || rect.x >= surface_width || rect.y >= surface_height {
        return None;
    }
    let max_w = surface_width - rect.x;
    let max_h = surface_height - rect.y;
    let w = if rect.width < max_w { rect.width } else { max_w };
    let h = if rect.height < max_h { rect.height } else { max_h };
    if w == 0 || h == 0 {
        None
    } else {
        Some(DirtyRect::new(rect.x, rect.y, w, h))
    }
}

/// Fast aligned 64-bit row blitter for 32bpp `Bgr8888` (`0xAARRGGBB` -> `[B, G, R, A]`).
///
/// Aligns the destination VRAM pointer to an 8-byte boundary, emits 4×64-bit unrolled
/// sequential stores (32 bytes = 8 pixels per loop iteration, ideal for x86 PAT Write-Combining
/// store buffers), and handles any leading/trailing odd pixel.
///
/// # Safety
/// - `dst` must be valid for writing `count` 32-bit pixels (4-byte aligned).
/// - `src` must be valid for reading `count` 32-bit pixels and must not overlap `dst`.
#[inline]
pub unsafe fn blit_row_bgr8888_u64(mut dst: *mut u32, mut src: *const u32, mut count: usize) {
    if count == 0 {
        return;
    }

    // Align destination to 8-byte boundary for optimal 64-bit WC burst combining.
    if ((dst as usize) & 7) != 0 {
        core::ptr::write_volatile(dst, *src);
        dst = dst.add(1);
        src = src.add(1);
        count -= 1;
    }

    // Unrolled 8-pixel (32-byte) 64-bit sequential writes.
    let mut dst64 = dst as *mut u64;
    let mut src_u32 = src;
    while count >= 8 {
        let p0 = core::ptr::read_unaligned(src_u32 as *const u64);
        let p1 = core::ptr::read_unaligned(src_u32.add(2) as *const u64);
        let p2 = core::ptr::read_unaligned(src_u32.add(4) as *const u64);
        let p3 = core::ptr::read_unaligned(src_u32.add(6) as *const u64);
        core::ptr::write_volatile(dst64, p0);
        core::ptr::write_volatile(dst64.add(1), p1);
        core::ptr::write_volatile(dst64.add(2), p2);
        core::ptr::write_volatile(dst64.add(3), p3);
        dst64 = dst64.add(4);
        src_u32 = src_u32.add(8);
        count -= 8;
    }

    while count >= 2 {
        let p = core::ptr::read_unaligned(src_u32 as *const u64);
        core::ptr::write_volatile(dst64, p);
        dst64 = dst64.add(1);
        src_u32 = src_u32.add(2);
        count -= 2;
    }

    if count == 1 {
        core::ptr::write_volatile(dst64 as *mut u32, *src_u32);
    }
}

/// Fast aligned 64-bit SWAR row blitter for 32bpp `Rgb8888` (`0xAARRGGBB` -> `[R, G, B, A]`).
///
/// Converts 2 pixels per 64-bit register via [`argb_to_rgb8888_x2`] with 4× unrolling.
///
/// # Safety
/// - `dst` must be valid for writing `count` 32-bit pixels (4-byte aligned).
/// - `src` must be valid for reading `count` 32-bit pixels and must not overlap `dst`.
#[inline]
pub unsafe fn blit_row_rgb8888_u64(mut dst: *mut u32, mut src: *const u32, mut count: usize) {
    if count == 0 {
        return;
    }

    if ((dst as usize) & 7) != 0 {
        core::ptr::write_volatile(dst, argb_to_rgb8888(*src));
        dst = dst.add(1);
        src = src.add(1);
        count -= 1;
    }

    let mut dst64 = dst as *mut u64;
    let mut src_u32 = src;
    while count >= 8 {
        let p0 = argb_to_rgb8888_x2(core::ptr::read_unaligned(src_u32 as *const u64));
        let p1 = argb_to_rgb8888_x2(core::ptr::read_unaligned(src_u32.add(2) as *const u64));
        let p2 = argb_to_rgb8888_x2(core::ptr::read_unaligned(src_u32.add(4) as *const u64));
        let p3 = argb_to_rgb8888_x2(core::ptr::read_unaligned(src_u32.add(6) as *const u64));
        core::ptr::write_volatile(dst64, p0);
        core::ptr::write_volatile(dst64.add(1), p1);
        core::ptr::write_volatile(dst64.add(2), p2);
        core::ptr::write_volatile(dst64.add(3), p3);
        dst64 = dst64.add(4);
        src_u32 = src_u32.add(8);
        count -= 8;
    }

    while count >= 2 {
        let p = argb_to_rgb8888_x2(core::ptr::read_unaligned(src_u32 as *const u64));
        core::ptr::write_volatile(dst64, p);
        dst64 = dst64.add(1);
        src_u32 = src_u32.add(2);
        count -= 2;
    }

    if count == 1 {
        core::ptr::write_volatile(dst64 as *mut u32, argb_to_rgb8888(*src_u32));
    }
}

/// SSE2 128-bit streaming row blitter for 32bpp `Bgr8888` when compiled with `+sse2`.
///
/// # Safety
/// - `dst` must be valid for writing `count` 32-bit pixels (4-byte aligned).
/// - `src` must be valid for reading `count` 32-bit pixels and must not overlap `dst`.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline]
unsafe fn blit_row_bgr8888_sse2(mut dst: *mut u32, mut src: *const u32, mut count: usize) {
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_store_si128};

    // Advance pixel-by-pixel until destination is 16-byte aligned.
    while count > 0 && ((dst as usize) & 15) != 0 {
        core::ptr::write_volatile(dst, *src);
        dst = dst.add(1);
        src = src.add(1);
        count -= 1;
    }

    // 16 pixels (64 bytes = 1 full x86 cache line / WC buffer) per iteration.
    while count >= 16 {
        let v0 = _mm_loadu_si128(src as *const __m128i);
        let v1 = _mm_loadu_si128(src.add(4) as *const __m128i);
        let v2 = _mm_loadu_si128(src.add(8) as *const __m128i);
        let v3 = _mm_loadu_si128(src.add(12) as *const __m128i);
        _mm_store_si128(dst as *mut __m128i, v0);
        _mm_store_si128(dst.add(4) as *mut __m128i, v1);
        _mm_store_si128(dst.add(8) as *mut __m128i, v2);
        _mm_store_si128(dst.add(12) as *mut __m128i, v3);
        dst = dst.add(16);
        src = src.add(16);
        count -= 16;
    }

    while count >= 4 {
        let v = _mm_loadu_si128(src as *const __m128i);
        _mm_store_si128(dst as *mut __m128i, v);
        dst = dst.add(4);
        src = src.add(4);
        count -= 4;
    }

    if count > 0 {
        blit_row_bgr8888_u64(dst, src, count);
    }
}

/// SSE2 128-bit row blitter with R/B channel swap for 32bpp `Rgb8888` when compiled with `+sse2`.
///
/// # Safety
/// - `dst` must be valid for writing `count` 32-bit pixels (4-byte aligned).
/// - `src` must be valid for reading `count` 32-bit pixels and must not overlap `dst`.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline]
unsafe fn blit_row_rgb8888_sse2(mut dst: *mut u32, mut src: *const u32, mut count: usize) {
    use core::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_slli_epi32,
        _mm_srli_epi32, _mm_store_si128,
    };

    while count > 0 && ((dst as usize) & 15) != 0 {
        core::ptr::write_volatile(dst, argb_to_rgb8888(*src));
        dst = dst.add(1);
        src = src.add(1);
        count -= 1;
    }

    let mask_ag = _mm_set1_epi32(0xFF00_FF00u32 as i32);
    let mask_b = _mm_set1_epi32(0x0000_00FFi32);

    while count >= 4 {
        let px = _mm_loadu_si128(src as *const __m128i);
        let ag = _mm_and_si128(px, mask_ag);
        let r_to_b = _mm_and_si128(_mm_srli_epi32::<16>(px), mask_b);
        let b_to_r = _mm_slli_epi32::<16>(_mm_and_si128(px, mask_b));
        let swapped = _mm_or_si128(ag, _mm_or_si128(r_to_b, b_to_r));
        _mm_store_si128(dst as *mut __m128i, swapped);
        dst = dst.add(4);
        src = src.add(4);
        count -= 4;
    }

    if count > 0 {
        blit_row_rgb8888_u64(dst, src, count);
    }
}

/// Blits `count` 32bpp pixels from `src` (`0xAARRGGBB`) into `dst` in `format`, selecting
/// SSE2 128-bit stores when enabled or aligned 64-bit SWAR stores otherwise.
///
/// # Safety
/// - `dst` must be valid for writing `count` 32-bit pixels (4-byte aligned).
/// - `src` must be valid for reading `count` 32-bit pixels and must not overlap `dst`.
#[inline]
pub unsafe fn blit_row_32bpp(dst: *mut u32, src: *const u32, count: usize, format: PixelFormat) {
    match format {
        PixelFormat::Bgr8888 => {
            #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
            {
                blit_row_bgr8888_sse2(dst, src, count);
            }
            #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
            {
                blit_row_bgr8888_u64(dst, src, count);
            }
        }
        PixelFormat::Rgb8888 => {
            #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
            {
                blit_row_rgb8888_sse2(dst, src, count);
            }
            #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
            {
                blit_row_rgb8888_u64(dst, src, count);
            }
        }
    }
}

/// Blits `count` pixels into a 24bpp packed linear framebuffer (Legacy VBE fallback).
///
/// # Safety
/// - `dst` must be valid for writing `count * 3` bytes.
/// - `src` must be valid for reading `count` 32-bit pixels.
unsafe fn blit_row_24bpp(mut dst: *mut u8, src: *const u32, count: usize, format: PixelFormat) {
    for i in 0..count {
        let px = *src.add(i);
        let b = (px & 0xFF) as u8;
        let g = ((px >> 8) & 0xFF) as u8;
        let r = ((px >> 16) & 0xFF) as u8;
        match format {
            PixelFormat::Bgr8888 => {
                core::ptr::write_volatile(dst, b);
                core::ptr::write_volatile(dst.add(1), g);
                core::ptr::write_volatile(dst.add(2), r);
            }
            PixelFormat::Rgb8888 => {
                core::ptr::write_volatile(dst, r);
                core::ptr::write_volatile(dst.add(1), g);
                core::ptr::write_volatile(dst.add(2), b);
            }
        }
        dst = dst.add(3);
    }
}

/// Clips `rect` to `fb`, validates source/destination buffer bounds, blits the dirty rectangle
/// from `pixels` (`0xAARRGGBB`, row stride `src_stride`), and issues an `sfence` to flush PAT WC
/// write-combining buffers.
///
/// Returns `Ok(Some(clipped))` if pixels were written, or `Ok(None)` if `rect` clipped to empty.
///
/// # Safety
/// `fb.virt_addr` must point to a valid, writable framebuffer allocation of at least `fb.size` bytes.
pub unsafe fn present_dirty_rect_to_framebuffer(
    fb: &FramebufferInfo,
    rect: DirtyRect,
    pixels: &[u32],
    src_stride: usize,
) -> Result<Option<DirtyRect>, HalError> {
    if fb.virt_addr == 0 || fb.width == 0 || fb.height == 0 || fb.stride < fb.width {
        return Err(HalError::NotInitialized);
    }
    let bytes_per_pixel = (fb.bpp as usize) / 8;
    if bytes_per_pixel != 4 && bytes_per_pixel != 3 {
        return Err(HalError::NotSupported);
    }

    let Some(clipped) = clip_dirty_rect(rect, fb.width, fb.height) else {
        return Ok(None);
    };

    if src_stride == 0 {
        return Err(HalError::InvalidParam);
    }
    let x = clipped.x as usize;
    let y = clipped.y as usize;
    let w = clipped.width as usize;
    let h = clipped.height as usize;

    let src_right = x.checked_add(w).ok_or(HalError::OutOfBounds)?;
    if src_right > src_stride {
        return Err(HalError::BufferTooSmall);
    }
    let last_row = y.checked_add(h - 1).ok_or(HalError::OutOfBounds)?;
    let last_src_end = last_row
        .checked_mul(src_stride)
        .and_then(|v| v.checked_add(src_right))
        .ok_or(HalError::OutOfBounds)?;
    if last_src_end > pixels.len() {
        return Err(HalError::BufferTooSmall);
    }

    let dst_pitch = fb.pitch_bytes();
    let last_dst_end = last_row
        .checked_mul(dst_pitch)
        .and_then(|v| v.checked_add(src_right.checked_mul(bytes_per_pixel)?))
        .ok_or(HalError::OutOfBounds)?;
    if last_dst_end > fb.size {
        return Err(HalError::OutOfBounds);
    }

    let fb_base = fb.virt_addr as *mut u8;
    let src_base = pixels.as_ptr();

    // Fast path: contiguous full-width blit when src_stride == fb.stride == width and 32bpp.
    if bytes_per_pixel == 4 && x == 0 && w == fb.stride as usize && src_stride == w {
        let total_pixels = w * h;
        let dst_ptr = fb_base.add(y * dst_pitch) as *mut u32;
        let src_ptr = src_base.add(y * src_stride);
        blit_row_32bpp(dst_ptr, src_ptr, total_pixels, fb.format);
    } else if bytes_per_pixel == 4 {
        for row in 0..h {
            let cur_y = y + row;
            let dst_ptr = fb_base.add(cur_y * dst_pitch + x * 4) as *mut u32;
            let src_ptr = src_base.add(cur_y * src_stride + x);
            blit_row_32bpp(dst_ptr, src_ptr, w, fb.format);
        }
    } else {
        for row in 0..h {
            let cur_y = y + row;
            let dst_ptr = fb_base.add(cur_y * dst_pitch + x * 3);
            let src_ptr = src_base.add(cur_y * src_stride + x);
            blit_row_24bpp(dst_ptr, src_ptr, w, fb.format);
        }
    }

    io::wc_sfence();
    Ok(Some(clipped))
}

/// Universal UEFI GOP / Legacy BIOS VBE linear framebuffer display adapter.
pub struct GopVbeDisplay {
    fb: FramebufferInfo,
    firmware: BootFirmware,
    pat_wc_enabled: bool,
    info: GpuDeviceInfo,
}

// Safety: `GopVbeDisplay` owns exclusive write access to its mapped framebuffer region.
unsafe impl Send for GopVbeDisplay {}

impl GopVbeDisplay {
    /// Initializes a universal linear framebuffer adapter from `boot_info.framebuffer`,
    /// automatically enabling PAT Write-Combining via `kernel_mm::map_framebuffer_wc` when
    /// the global kernel page table is active.
    pub fn from_boot_info(boot_info: &BootInfo, hhdm_offset: u64) -> Result<Self, HalError> {
        Self::new(boot_info.framebuffer, boot_info.firmware, hhdm_offset)
    }

    /// Initializes a universal linear framebuffer adapter from an explicit [`FramebufferInfo`].
    pub fn new(
        mut fb: FramebufferInfo,
        firmware: BootFirmware,
        hhdm_offset: u64,
    ) -> Result<Self, HalError> {
        if !fb.is_valid() {
            return Err(HalError::NoDevice);
        }
        let min_size = fb.pitch_bytes().saturating_mul(fb.height as usize);
        if min_size == 0 {
            return Err(HalError::InvalidParam);
        }
        if fb.size == 0 {
            fb.size = min_size;
        } else if fb.size < min_size {
            return Err(HalError::BufferTooSmall);
        }

        let (virt_addr, pat_wc_enabled) =
            io::map_framebuffer_wc_or_fallback(fb.phys_addr, fb.size, hhdm_offset, fb.virt_addr);
        fb.virt_addr = virt_addr;

        Ok(Self::build(fb, firmware, pat_wc_enabled))
    }

    /// Constructs a `GopVbeDisplay` directly over an already-mapped memory buffer (useful for
    /// host unit tests or pre-mapped virtual framebuffers).
    ///
    /// # Safety
    /// `fb.virt_addr` must point to a valid writable buffer of at least `fb.size` bytes for the
    /// lifetime of this adapter.
    pub unsafe fn from_mapped(
        mut fb: FramebufferInfo,
        firmware: BootFirmware,
        pat_wc_enabled: bool,
    ) -> Result<Self, HalError> {
        if fb.virt_addr == 0 || fb.width == 0 || fb.height == 0 || fb.stride < fb.width || fb.bpp < 24 {
            return Err(HalError::InvalidParam);
        }
        let min_size = fb.pitch_bytes().saturating_mul(fb.height as usize);
        if fb.size == 0 {
            fb.size = min_size;
        } else if fb.size < min_size {
            return Err(HalError::BufferTooSmall);
        }
        Ok(Self::build(fb, firmware, pat_wc_enabled))
    }

    fn build(fb: FramebufferInfo, firmware: BootFirmware, pat_wc_enabled: bool) -> Self {
        let mode = DisplayMode::new(fb.width, fb.height, fb.bpp, 60);
        let (vendor_name, model_name, driver_name) = match firmware {
            BootFirmware::Uefi => (
                "UEFI Firmware",
                "UEFI GOP Linear Framebuffer",
                "astralis-gop",
            ),
            BootFirmware::LegacyBios => (
                "Legacy BIOS",
                "VESA VBE Linear Framebuffer",
                "astralis-vbe",
            ),
        };

        let info = GpuDeviceInfo {
            vendor_id: 0,
            device_id: 0,
            vendor_name: String::from(vendor_name),
            model_name: String::from(model_name),
            architecture: String::from("Linear Framebuffer"),
            driver_name: String::from(driver_name),
            vram_bytes: fb.size as u64,
            bar0_phys: 0,
            vram_phys: fb.phys_addr,
            pat_wc_enabled,
            current_mode: mode,
            hw_cursor_supported: false,
            dirty_rect_supported: true,
        };

        Self {
            fb,
            firmware,
            pat_wc_enabled,
            info,
        }
    }

    /// Remaps this framebuffer with PAT Write-Combining (`PAT_INDEX_WC = 1`) using an explicit
    /// [`PageTableMapper`] and [`FrameSource`], updating `virt_addr` and `pat_wc_enabled`.
    pub fn enable_pat_wc_with_mapper(
        &mut self,
        mapper: &mut PageTableMapper,
        frames: &mut impl FrameSource,
    ) -> Result<u64, MapError> {
        if self.fb.phys_addr == 0 || self.fb.size == 0 {
            return Err(MapError::InvalidRange);
        }
        let virt = mapper.map_framebuffer_wc(self.fb.phys_addr, self.fb.size, frames)?;
        self.fb.virt_addr = virt;
        self.pat_wc_enabled = true;
        self.info.pat_wc_enabled = true;
        Ok(virt)
    }

    /// Attempts to enable PAT Write-Combining on the global `kernel_mm::KERNEL_PAGE_TABLE`.
    pub fn enable_pat_wc_global(&mut self) -> Result<u64, MapError> {
        if self.fb.phys_addr == 0 || self.fb.size == 0 {
            return Err(MapError::InvalidRange);
        }
        let virt = kernel_mm::map_framebuffer_wc(self.fb.phys_addr, self.fb.size)?;
        self.fb.virt_addr = virt;
        self.pat_wc_enabled = true;
        self.info.pat_wc_enabled = true;
        Ok(virt)
    }

    /// Associates discovered PCIe GPU telemetry (NVIDIA/AMD/Intel) with this active GOP/VBE
    /// framebuffer so Device Manager and System Info display the real GPU identity.
    pub fn attach_pci_metadata(&mut self, pci_gpu: &GpuDeviceInfo) {
        self.info.vendor_id = pci_gpu.vendor_id;
        self.info.device_id = pci_gpu.device_id;
        self.info.vendor_name = pci_gpu.vendor_name.clone();
        self.info.model_name = pci_gpu.model_name.clone();
        self.info.architecture = pci_gpu.architecture.clone();
        if pci_gpu.bar0_phys != 0 {
            self.info.bar0_phys = pci_gpu.bar0_phys;
        }
        if pci_gpu.vram_bytes > self.info.vram_bytes {
            self.info.vram_bytes = pci_gpu.vram_bytes;
        }
        if pci_gpu.vram_phys != 0 && self.info.vram_phys == 0 {
            self.info.vram_phys = pci_gpu.vram_phys;
        }
    }

    /// Returns whether PAT Write-Combining is enabled for this framebuffer mapping.
    pub const fn pat_wc_enabled(&self) -> bool {
        self.pat_wc_enabled
    }

    /// Returns the firmware source (`Uefi` or `LegacyBios`) that provided this framebuffer.
    pub const fn firmware(&self) -> BootFirmware {
        self.firmware
    }
}

impl DisplayAdapter for GopVbeDisplay {
    fn info(&self) -> GpuDeviceInfo {
        self.info.clone()
    }

    fn current_mode(&self) -> DisplayMode {
        self.info.current_mode
    }

    fn supported_modes(&self) -> Vec<DisplayMode> {
        vec![self.info.current_mode]
    }

    fn set_mode(&mut self, width: u32, height: u32) -> Result<DisplayMode, HalError> {
        if width == self.fb.width && height == self.fb.height {
            Ok(self.info.current_mode)
        } else {
            Err(HalError::NotSupported)
        }
    }

    fn framebuffer_info(&self) -> FramebufferInfo {
        self.fb
    }

    fn present_rect(
        &mut self,
        rect: DirtyRect,
        pixels: &[u32],
        src_stride: usize,
    ) -> Result<(), HalError> {
        // Safety: `self.fb.virt_addr` was validated during construction/mapping.
        unsafe {
            present_dirty_rect_to_framebuffer(&self.fb, rect, pixels, src_stride)?;
        }
        Ok(())
    }
}
