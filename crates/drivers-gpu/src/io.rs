//! Low-level x86-64 hardware I/O, MMIO, Write-Combining fence, and PAT mapping helpers
//! for `drivers-gpu`.
//!
//! Privileged x86 `in`/`out` instructions are gated to `x86_64-unknown-none` bare metal so
//! Linux host unit tests never fault in Ring 3.

#![allow(dead_code)]

use core::sync::atomic::{fence, Ordering};

/// Reads a 16-bit word from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port.
#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::inw(port)
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = port;
        0xFFFF
    }
}

/// Writes a 16-bit word to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port.
#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::outw(port, value);
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Reads a 32-bit doubleword from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port.
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::inl(port)
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = port;
        0xFFFF_FFFF
    }
}

/// Writes a 32-bit doubleword to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port.
#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::outl(port, value);
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Volatile 32-bit MMIO read from mapped virtual address `addr`.
///
/// # Safety
/// `addr` must point to a valid, 4-byte-aligned mapped MMIO register.
#[inline]
pub unsafe fn mmio_read_u32(addr: u64) -> u32 {
    core::ptr::read_volatile(addr as *const u32)
}

/// Volatile 32-bit MMIO write to mapped virtual address `addr`.
///
/// # Safety
/// `addr` must point to a valid, 4-byte-aligned mapped MMIO register.
#[inline]
pub unsafe fn mmio_write_u32(addr: u64, value: u32) {
    core::ptr::write_volatile(addr as *mut u32, value);
}

/// Flushes x86-64 Write-Combining (PAT WC) store buffers so VRAM writes become globally
/// visible to GPU scanout/FIFO engines before subsequent MMIO or command-ring writes.
#[inline]
pub fn wc_sfence() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        // `sfence` is mandatory on all x86-64 CPUs and does not touch XMM/FPU state.
        core::arch::asm!("sfence", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        fence(Ordering::Release);
    }
}

/// Full memory barrier for MMIO / FIFO producer-consumer ordering.
#[inline]
pub fn memory_barrier() {
    fence(Ordering::SeqCst);
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("mfence", options(nostack, preserves_flags));
    }
}

/// Maps a linear GPU framebuffer physical range `[phys .. phys + len)` with PAT
/// Write-Combining (`WC`) via `kernel_mm::map_framebuffer_wc`, returning `(virt_addr, pat_wc_enabled)`.
///
/// If the global kernel page table is not yet initialized (e.g. early boot or host tests),
/// falls back to `fallback_virt` (if non-zero) or `hhdm_offset + phys` with `pat_wc_enabled = false`.
pub fn map_framebuffer_wc_or_fallback(
    phys: u64,
    len: usize,
    hhdm_offset: u64,
    fallback_virt: u64,
) -> (u64, bool) {
    if phys != 0 && len > 0 {
        if let Ok(virt) = kernel_mm::map_framebuffer_wc(phys, len) {
            return (virt, true);
        }
    }
    let virt = if fallback_virt != 0 {
        fallback_virt
    } else {
        hhdm_offset.wrapping_add(phys)
    };
    (virt, false)
}

/// Maps a hardware MMIO physical range `[phys .. phys + len)` as strongly Uncacheable (`UC`)
/// via `kernel_mm::map_mmio`, falling back to `hhdm_offset + phys` if the global kernel page
/// table is not yet initialized.
pub fn map_mmio_uc_or_fallback(phys: u64, len: usize, hhdm_offset: u64) -> u64 {
    if phys != 0 && len > 0 {
        if let Ok(virt) = kernel_mm::map_mmio(phys, len) {
            return virt;
        }
    }
    hhdm_offset.wrapping_add(phys)
}
