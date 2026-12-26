//! Low-level x86-64 port I/O, volatile MMIO, and bounded delay helpers for audio drivers.
//!
//! Privileged x86 instructions (`in`/`out`) and bare-metal timer calls are gated strictly
//! behind `cfg(all(target_arch = "x86_64", target_os = "none"))` so host unit tests run
//! safely in Ring 3 without faulting.

#![allow(dead_code)]

/// Reads a byte from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid readable hardware I/O port.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        let value: u8;
        core::arch::asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags),
        );
        value
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = port;
        0
    }
}

/// Writes a byte to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid writable hardware I/O port.
#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        core::arch::asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Emits a small (~1 µs) I/O delay via POST diagnostic port `0x80`.
#[inline]
pub fn io_wait() {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    unsafe {
        outb(0x80, 0);
    }
}

/// Busy-waits for `micros` microseconds on bare metal (no-op on host tests).
#[inline]
pub fn delay_us(micros: u64) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::busy_wait_us(micros);
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = micros;
    }
}

/// Returns monotonic uptime in milliseconds on bare metal (`0` on host tests).
#[inline]
pub fn uptime_ms() -> u64 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::uptime_ms()
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        0
    }
}

/// Volatile 8-bit MMIO read.
///
/// # Safety
/// `addr` must be a valid mapped MMIO address.
#[inline]
pub unsafe fn mmio_read_u8(addr: u64) -> u8 {
    core::ptr::read_volatile(addr as *const u8)
}

/// Volatile 16-bit MMIO read.
///
/// # Safety
/// `addr` must be a valid, 2-byte-aligned mapped MMIO address.
#[inline]
pub unsafe fn mmio_read_u16(addr: u64) -> u16 {
    core::ptr::read_volatile(addr as *const u16)
}

/// Volatile 32-bit MMIO read.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned mapped MMIO address.
#[inline]
pub unsafe fn mmio_read_u32(addr: u64) -> u32 {
    core::ptr::read_volatile(addr as *const u32)
}

/// Volatile 8-bit MMIO write.
///
/// # Safety
/// `addr` must be a valid mapped MMIO address.
#[inline]
pub unsafe fn mmio_write_u8(addr: u64, value: u8) {
    core::ptr::write_volatile(addr as *mut u8, value);
}

/// Volatile 16-bit MMIO write.
///
/// # Safety
/// `addr` must be a valid, 2-byte-aligned mapped MMIO address.
#[inline]
pub unsafe fn mmio_write_u16(addr: u64, value: u16) {
    core::ptr::write_volatile(addr as *mut u16, value);
}

/// Volatile 32-bit MMIO write.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned mapped MMIO address.
#[inline]
pub unsafe fn mmio_write_u32(addr: u64, value: u32) {
    core::ptr::write_volatile(addr as *mut u32, value);
}

/// Processor spin-wait hint.
#[inline]
pub fn cpu_pause() {
    core::hint::spin_loop();
}
