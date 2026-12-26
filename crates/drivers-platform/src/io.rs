//! Low-level x86-64 hardware I/O primitives (port I/O, volatile MMIO, CPUID, hints).
//!
//! Real privileged instructions (`in`/`out`, `cli`, `hlt`) are compiled only for
//! bare-metal `x86_64-unknown-none` targets so host `cargo test` runs safely in Ring 3.

#![allow(dead_code)]

/// Reads a single byte from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port for reading.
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
        0xFF
    }
}

/// Writes a single byte to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port for writing.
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

/// Reads a 16-bit word from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid 16-bit hardware I/O port.
#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        let value: u16;
        core::arch::asm!(
            "in ax, dx",
            in("dx") port,
            out("ax") value,
            options(nomem, nostack, preserves_flags),
        );
        value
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
/// Caller must ensure `port` is a valid 16-bit hardware I/O port.
#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        core::arch::asm!(
            "out dx, ax",
            in("dx") port,
            in("ax") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Reads a 32-bit double-word from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid 32-bit hardware I/O port.
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        let value: u32;
        core::arch::asm!(
            "in eax, dx",
            in("dx") port,
            out("eax") value,
            options(nomem, nostack, preserves_flags),
        );
        value
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = port;
        0xFFFF_FFFF
    }
}

/// Writes a 32-bit double-word to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid 32-bit hardware I/O port.
#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        core::arch::asm!(
            "out dx, eax",
            in("dx") port,
            in("eax") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Small (~1 µs) I/O delay using POST diagnostic port `0x80`.
#[inline]
pub fn io_wait() {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    unsafe {
        outb(0x80, 0);
    }
}

/// Performs a volatile MMIO 8-bit read at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_read_u8(addr: u64) -> u8 {
    core::ptr::read_volatile(addr as *const u8)
}

/// Performs a volatile MMIO 16-bit read at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid, 2-byte-aligned mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_read_u16(addr: u64) -> u16 {
    core::ptr::read_volatile(addr as *const u16)
}

/// Performs a volatile MMIO 32-bit read at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_read_u32(addr: u64) -> u32 {
    core::ptr::read_volatile(addr as *const u32)
}

/// Performs a volatile MMIO 64-bit read at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid, 8-byte-aligned mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_read_u64(addr: u64) -> u64 {
    core::ptr::read_volatile(addr as *const u64)
}

/// Performs a volatile MMIO 8-bit write at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_write_u8(addr: u64, value: u8) {
    core::ptr::write_volatile(addr as *mut u8, value);
}

/// Performs a volatile MMIO 16-bit write at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid, 2-byte-aligned mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_write_u16(addr: u64, value: u16) {
    core::ptr::write_volatile(addr as *mut u16, value);
}

/// Performs a volatile MMIO 32-bit write at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_write_u32(addr: u64, value: u32) {
    core::ptr::write_volatile(addr as *mut u32, value);
}

/// Performs a volatile MMIO 64-bit write at virtual address `addr`.
///
/// # Safety
/// `addr` must be a valid, 8-byte-aligned mapped MMIO virtual address.
#[inline]
pub unsafe fn mmio_write_u64(addr: u64, value: u64) {
    core::ptr::write_volatile(addr as *mut u64, value);
}

/// Result of an x86 `CPUID` query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuidResult {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

/// Executes `CPUID` with `leaf` (`EAX`) and `subleaf` (`ECX`).
///
/// Safe on all x86-64 systems (including Ring 3), preserving `rbx` cleanly.
#[inline]
pub fn cpuid(leaf: u32, subleaf: u32) -> CpuidResult {
    #[cfg(target_arch = "x86_64")]
    {
        let eax: u32;
        let ebx_raw: u64;
        let ecx: u32;
        let edx: u32;
        unsafe {
            core::arch::asm!(
                "mov {tmp}, rbx",
                "cpuid",
                "xchg {tmp}, rbx",
                inout("eax") leaf => eax,
                inout("ecx") subleaf => ecx,
                tmp = out(reg) ebx_raw,
                lateout("edx") edx,
                options(nomem, nostack, preserves_flags),
            );
        }
        CpuidResult {
            eax,
            ebx: ebx_raw as u32,
            ecx,
            edx,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (leaf, subleaf);
        CpuidResult::default()
    }
}

/// Emits a processor spin-wait pause hint.
#[inline]
pub fn cpu_pause() {
    core::hint::spin_loop();
}
