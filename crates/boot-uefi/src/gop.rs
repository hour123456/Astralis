//! UEFI Graphics Output Protocol (GOP) initialization and mode selection.
//!
//! Queries all available GOP modes and selects the preferred 32bpp linear
//! BGRA/RGBA framebuffer in strict priority order:
//! 1. `1280x800`
//! 2. `1280x720`
//! 3. `1024x768`
//! 4. Highest 32bpp mode within `800x600 ..= 1920x1080`
//! 5. Fallback: any valid 32bpp linear mode

use core::ffi::c_void;
use core::ptr;

use astralis_abi::{FramebufferInfo, PixelFormat, DEFAULT_HHDM_OFFSET};

use crate::serial_println;
use crate::uefi::{
    is_error, BootServices, GraphicsOutputModeInformation, GraphicsOutputProtocol,
    GraphicsPixelFormat, Handle, LocateSearchType, GRAPHICS_OUTPUT_PROTOCOL_GUID,
};

#[derive(Debug, Clone, Copy)]
struct ModeCandidate {
    mode_id: u32,
    rank: u64,
    width: u32,
    height: u32,
    format: PixelFormat,
}

/// Decodes a UEFI GOP mode into a 32bpp `astralis_abi::PixelFormat`, or `None`
/// if the mode is `BltOnly` or uses an unsupported channel layout.
fn decode_pixel_format(info: &GraphicsOutputModeInformation) -> Option<PixelFormat> {
    match info.pixel_format {
        GraphicsPixelFormat::BlueGreenRedReserved8BitPerColor => Some(PixelFormat::Bgr8888),
        GraphicsPixelFormat::RedGreenBlueReserved8BitPerColor => Some(PixelFormat::Rgb8888),
        GraphicsPixelFormat::BitMask => {
            let m = info.pixel_information;
            if m.red_mask == 0x00FF_0000 && m.green_mask == 0x0000_FF00 && m.blue_mask == 0x0000_00FF
            {
                Some(PixelFormat::Bgr8888)
            } else if m.red_mask == 0x0000_00FF
                && m.green_mask == 0x0000_FF00
                && m.blue_mask == 0x00FF_0000
            {
                Some(PixelFormat::Rgb8888)
            } else {
                None
            }
        }
        GraphicsPixelFormat::BltOnly | GraphicsPixelFormat::FormatMax => None,
    }
}

/// Assigns a monotonic priority score to a 32bpp mode (higher is better).
fn score_mode(width: u32, height: u32, format: PixelFormat) -> u64 {
    let bgr_tiebreak = if format == PixelFormat::Bgr8888 { 1u64 } else { 0u64 };
    let pixels = (width as u64).saturating_mul(height as u64);

    if width == 1280 && height == 800 {
        (5u64 << 48) | bgr_tiebreak
    } else if width == 1280 && height == 720 {
        (4u64 << 48) | bgr_tiebreak
    } else if width == 1024 && height == 768 {
        (3u64 << 48) | bgr_tiebreak
    } else if (800..=1920).contains(&width) && (600..=1080).contains(&height) {
        (2u64 << 48) | (pixels << 1) | bgr_tiebreak
    } else if width >= 640 && height >= 480 {
        // Fallback for non-standard panels outside [800x600..1920x1080].
        (1u64 << 48) | (pixels.min(1u64 << 46) << 1) | bgr_tiebreak
    } else {
        bgr_tiebreak
    }
}

/// Locates a GOP instance exposing a linear framebuffer.
unsafe fn locate_gop(bs: &BootServices) -> *mut GraphicsOutputProtocol {
    // First try direct LocateProtocol (fast path on almost all firmware).
    let mut gop_ptr: *mut c_void = ptr::null_mut();
    let status = (bs.locate_protocol)(
        &GRAPHICS_OUTPUT_PROTOCOL_GUID,
        ptr::null_mut(),
        &mut gop_ptr,
    );
    if !is_error(status) && !gop_ptr.is_null() {
        let gop = gop_ptr as *mut GraphicsOutputProtocol;
        if !(*gop).mode.is_null() && (*(*gop).mode).max_mode > 0 {
            return gop;
        }
    }

    // Fallback: enumerate all handles supporting GOP and pick the first valid one.
    let mut handle_count: usize = 0;
    let mut handles: *mut Handle = ptr::null_mut();
    let status = (bs.locate_handle_buffer)(
        LocateSearchType::ByProtocol,
        &GRAPHICS_OUTPUT_PROTOCOL_GUID,
        ptr::null_mut(),
        &mut handle_count,
        &mut handles,
    );
    if is_error(status) || handles.is_null() || handle_count == 0 {
        return ptr::null_mut();
    }

    let mut found: *mut GraphicsOutputProtocol = ptr::null_mut();
    let handle_slice = core::slice::from_raw_parts(handles, handle_count);
    for &h in handle_slice {
        let mut proto: *mut c_void = ptr::null_mut();
        let st = (bs.handle_protocol)(h, &GRAPHICS_OUTPUT_PROTOCOL_GUID, &mut proto);
        if !is_error(st) && !proto.is_null() {
            let gop = proto as *mut GraphicsOutputProtocol;
            if !(*gop).mode.is_null() && (*(*gop).mode).max_mode > 0 {
                found = gop;
                break;
            }
        }
    }

    let _ = (bs.free_pool)(handles as *mut c_void);
    found
}

/// Configures UEFI GOP to the best matching 32bpp mode and returns `FramebufferInfo`.
pub unsafe fn init_framebuffer(bs: &BootServices) -> FramebufferInfo {
    let gop = locate_gop(bs);
    if gop.is_null() {
        serial_println!("[UEFI] Warning: Graphics Output Protocol unavailable (headless mode)");
        return FramebufferInfo::empty();
    }

    let mode_ptr = (*gop).mode;
    if mode_ptr.is_null() {
        serial_println!("[UEFI] Warning: GOP mode table is null");
        return FramebufferInfo::empty();
    }

    let max_mode = (*mode_ptr).max_mode;
    let current_mode = (*mode_ptr).mode;
    serial_println!(
        "[UEFI] GOP detected: {} modes available (current mode={})",
        max_mode,
        current_mode
    );

    let mut best: Option<ModeCandidate> = None;

    for mode_id in 0..max_mode {
        let mut info_size: usize = 0;
        let mut info_ptr: *const GraphicsOutputModeInformation = ptr::null();
        let status = ((*gop).query_mode)(gop, mode_id, &mut info_size, &mut info_ptr);
        if is_error(status) || info_ptr.is_null() {
            continue;
        }

        let info = *info_ptr;
        let _ = (bs.free_pool)(info_ptr as *mut c_void);

        if info.horizontal_resolution == 0 || info.vertical_resolution == 0 {
            continue;
        }
        let Some(format) = decode_pixel_format(&info) else {
            continue;
        };

        let rank = score_mode(info.horizontal_resolution, info.vertical_resolution, format);
        let replace = match best {
            None => true,
            Some(prev) => rank > prev.rank,
        };
        if replace {
            best = Some(ModeCandidate {
                mode_id,
                rank,
                width: info.horizontal_resolution,
                height: info.vertical_resolution,
                format,
            });
        }
    }

    if let Some(chosen) = best {
        serial_println!(
            "[UEFI] Selecting GOP mode {}: {}x{} 32bpp ({:?})",
            chosen.mode_id,
            chosen.width,
            chosen.height,
            chosen.format
        );
        if chosen.mode_id != current_mode {
            let status = ((*gop).set_mode)(gop, chosen.mode_id);
            if is_error(status) {
                serial_println!(
                    "[UEFI] Warning: GOP SetMode({}) failed (status={:#x}); keeping mode {}",
                    chosen.mode_id,
                    status,
                    current_mode
                );
            }
        }
    } else {
        serial_println!("[UEFI] Warning: No 32bpp linear GOP mode found; inspecting current mode");
    }

    // Read back the active GOP mode state after SetMode.
    let active_mode = (*gop).mode;
    if active_mode.is_null() || (*active_mode).info.is_null() {
        return FramebufferInfo::empty();
    }

    let info = *(*active_mode).info;
    let phys_addr = (*active_mode).frame_buffer_base;
    if phys_addr == 0 {
        serial_println!("[UEFI] Warning: GOP FrameBufferBase is 0");
        return FramebufferInfo::empty();
    }

    let Some(format) = decode_pixel_format(&info) else {
        serial_println!(
            "[UEFI] Warning: Active GOP mode pixel format {:?} is not a 32bpp linear framebuffer",
            info.pixel_format
        );
        return FramebufferInfo::empty();
    };

    let width = info.horizontal_resolution;
    let height = info.vertical_resolution;
    let stride = info.pixels_per_scan_line.max(width);
    let min_bytes = (stride as usize).saturating_mul(height as usize).saturating_mul(4);
    let size = (*active_mode).frame_buffer_size.max(min_bytes);
    let virt_addr = DEFAULT_HHDM_OFFSET.wrapping_add(phys_addr);

    let fb = FramebufferInfo {
        phys_addr,
        virt_addr,
        size,
        width,
        height,
        stride,
        bpp: 32,
        format,
    };

    serial_println!(
        "[UEFI] Framebuffer ready: {}x{} (stride {}) 32bpp {:?} phys={:#018x} size={:#x}",
        fb.width,
        fb.height,
        fb.stride,
        fb.format,
        fb.phys_addr,
        fb.size
    );
    fb
}
